//! `SQLite` operations for labels, async jobs, multi-takes, and persistent queue hold.

use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::db::{Db, HoldRecord, JobRecord, Label, TakeRecord, now};

#[derive(Clone, Debug)]
pub struct NewJob {
    pub id: String,
    pub label_id: String,
    pub text: String,
    pub voice_id: Option<i64>,
    pub character: Option<String>,
    pub mode: String,
    pub caption: String,
    pub reference_ids: Vec<i64>,
    pub source_generation_id: Option<i64>,
    pub dictionary_enabled: bool,
    pub speed: f64,
    pub silence: f64,
    pub base_params: Value,
}

#[derive(Clone, Debug)]
pub struct NewTake {
    pub id: String,
    pub engine: String,
    pub model: String,
    pub preset_id: String,
    pub seed: Option<String>,
    pub params: Value,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeleteLabelError {
    Protected,
    NotFound,
    NotEmpty,
}

impl Db {
    // ---- Labels ----

    pub fn labels(&self) -> rusqlite::Result<Vec<Label>> {
        let mut stmt = self.conn().prepare(
            "SELECT l.id, l.name, l.position, l.created_at,
                    (SELECT COUNT(*) FROM jobs j WHERE j.label_id = l.id)
             FROM labels l ORDER BY l.position ASC, l.created_at ASC",
        )?;
        stmt.query_map([], |row| {
            Ok(Label {
                id: row.get(0)?,
                name: row.get(1)?,
                position: row.get(2)?,
                created_at: row.get(3)?,
                job_count: row.get(4)?,
            })
        })?
        .collect()
    }

    pub fn label_exists(&self, id: &str) -> rusqlite::Result<bool> {
        let exists: Option<i64> = self
            .conn()
            .query_row("SELECT 1 FROM labels WHERE id = ?1", [id], |row| row.get(0))
            .optional()?;
        Ok(exists.is_some())
    }

    pub fn create_label(&self, name: &str) -> rusqlite::Result<Label> {
        let id = format!("lbl-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let next_pos: i64 = self.conn().query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM labels",
            [],
            |row| row.get(0),
        )?;
        let created_at = now();
        self.conn().execute(
            "INSERT INTO labels (id, name, position, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, name, next_pos, created_at],
        )?;
        Ok(Label {
            id,
            name: name.to_owned(),
            position: next_pos,
            created_at,
            job_count: 0,
        })
    }

    pub fn rename_label(&self, id: &str, name: &str) -> rusqlite::Result<Option<Label>> {
        let changed = self.conn().execute(
            "UPDATE labels SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        Ok(self.labels()?.into_iter().find(|l| l.id == id))
    }

    pub fn reorder_labels(&mut self, ids: &[String]) -> rusqlite::Result<Vec<Label>> {
        let tx = self.conn_mut().transaction()?;
        for (idx, id) in ids.iter().enumerate() {
            tx.execute(
                "UPDATE labels SET position = ?2 WHERE id = ?1",
                params![id, i64::try_from(idx).unwrap_or(i64::MAX)],
            )?;
        }
        tx.commit()?;
        self.labels()
    }

    pub fn delete_label(&self, id: &str) -> rusqlite::Result<Result<(), DeleteLabelError>> {
        if id == "default" {
            return Ok(Err(DeleteLabelError::Protected));
        }
        if !self.label_exists(id)? {
            return Ok(Err(DeleteLabelError::NotFound));
        }
        let job_count: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM jobs WHERE label_id = ?1",
            [id],
            |row| row.get(0),
        )?;
        let script_count: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM scripts WHERE label_id = ?1",
            [id],
            |row| row.get(0),
        )?;
        if job_count > 0 || script_count > 0 {
            return Ok(Err(DeleteLabelError::NotEmpty));
        }
        self.conn()
            .execute("DELETE FROM labels WHERE id = ?1", [id])?;
        Ok(Ok(()))
    }

    // ---- Jobs & Takes ----

    pub fn create_job(&mut self, job: &NewJob, takes: &[NewTake]) -> rusqlite::Result<JobRecord> {
        let tx = self.conn_mut().transaction()?;
        let created_at = now();
        tx.execute(
            "INSERT INTO jobs (id, label_id, created_at, text, voice_id, character, mode, caption,
             reference_ids, source_generation_id, dictionary_enabled, speed, silence, base_params)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                job.id,
                job.label_id,
                created_at,
                job.text,
                job.voice_id,
                job.character,
                job.mode,
                job.caption,
                Value::from(job.reference_ids.clone()).to_string(),
                job.source_generation_id,
                job.dictionary_enabled,
                job.speed,
                job.silence,
                job.base_params.to_string(),
            ],
        )?;
        for (idx, take) in takes.iter().enumerate() {
            tx.execute(
                "INSERT INTO takes (id, job_id, position, created_at, engine, model, preset_id, seed, params, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued')",
                params![
                    take.id,
                    job.id,
                    i64::try_from(idx).unwrap_or(i64::MAX),
                    created_at,
                    take.engine,
                    take.model,
                    take.preset_id,
                    take.seed,
                    take.params.to_string(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(self.job(&job.id)?.expect("inserted above"))
    }

    pub fn append_takes(
        &mut self,
        job_id: &str,
        takes: &[NewTake],
    ) -> rusqlite::Result<Option<JobRecord>> {
        let exists: Option<i64> = self
            .conn()
            .query_row("SELECT 1 FROM jobs WHERE id = ?1", [job_id], |r| r.get(0))
            .optional()?;
        if exists.is_none() {
            return Ok(None);
        }
        let tx = self.conn_mut().transaction()?;
        let base_pos: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM takes WHERE job_id = ?1",
            [job_id],
            |row| row.get(0),
        )?;
        let created_at = now();
        for (offset, take) in takes.iter().enumerate() {
            let next_pos = base_pos + i64::try_from(offset).unwrap_or(0);
            tx.execute(
                "INSERT INTO takes (id, job_id, position, created_at, engine, model, preset_id, seed, params, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'queued')",
                params![
                    take.id,
                    job_id,
                    next_pos,
                    created_at,
                    take.engine,
                    take.model,
                    take.preset_id,
                    take.seed,
                    take.params.to_string(),
                ],
            )?;
        }
        tx.commit()?;
        self.job(job_id)
    }

    pub fn jobs(&self, label_id: Option<&str>) -> rusqlite::Result<Vec<JobRecord>> {
        let mut records = if let Some(label) = label_id {
            let mut stmt = self.conn().prepare(&format!(
                "{SELECT_JOB} WHERE label_id = ?1 ORDER BY created_at DESC, rowid DESC"
            ))?;
            stmt.query_map([label], job_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = self.conn().prepare(&format!(
                "{SELECT_JOB} ORDER BY created_at DESC, rowid DESC"
            ))?;
            stmt.query_map([], job_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for job in &mut records {
            job.takes = self.takes_for_job(&job.id)?;
        }
        Ok(records)
    }

    pub fn job(&self, id: &str) -> rusqlite::Result<Option<JobRecord>> {
        let Some(mut job) = self
            .conn()
            .query_row(&format!("{SELECT_JOB} WHERE id = ?1"), [id], job_row)
            .optional()?
        else {
            return Ok(None);
        };
        job.takes = self.takes_for_job(&job.id)?;
        Ok(Some(job))
    }

    pub fn take(&self, id: &str) -> rusqlite::Result<Option<TakeRecord>> {
        self.conn()
            .query_row(&format!("{SELECT_TAKE} WHERE id = ?1"), [id], take_row)
            .optional()
    }

    pub fn takes_for_job(&self, job_id: &str) -> rusqlite::Result<Vec<TakeRecord>> {
        let mut stmt = self.conn().prepare(&format!(
            "{SELECT_TAKE} WHERE job_id = ?1 ORDER BY position ASC, created_at ASC"
        ))?;
        stmt.query_map([job_id], take_row)?.collect()
    }

    pub fn next_queued_take(&self) -> rusqlite::Result<Option<TakeRecord>> {
        self.conn()
            .query_row(
                &format!(
                    "{SELECT_TAKE} WHERE status = 'queued' ORDER BY created_at ASC, position ASC LIMIT 1"
                ),
                [],
                take_row,
            )
            .optional()
    }

    /// Re-queues any take that was left `running` when the server stopped unexpectedly.
    pub fn recover_interrupted_takes(&self) -> rusqlite::Result<usize> {
        self.conn().execute(
            "UPDATE takes SET status = 'queued', error = '' WHERE status = 'running'",
            [],
        )
    }

    pub fn mark_take_running(&self, id: &str) -> rusqlite::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE takes SET status = 'running', error = '' WHERE id = ?1 AND status = 'queued'",
            [id],
        )? > 0)
    }

    pub fn mark_take_done(
        &self,
        id: &str,
        generation_id: i64,
        model: &str,
        seed: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.conn().execute(
            "UPDATE takes SET status = 'done', error = '', generation_id = ?2, model = ?3, seed = ?4 WHERE id = ?1",
            params![id, generation_id, model, seed],
        )?;
        Ok(())
    }

    pub fn mark_take_failed(&self, id: &str, error: &str) -> rusqlite::Result<()> {
        self.conn().execute(
            "UPDATE takes SET status = 'failed', error = ?2 WHERE id = ?1 AND status IN ('queued', 'running')",
            params![id, error],
        )?;
        Ok(())
    }

    pub fn mark_take_canceled(&self, id: &str) -> rusqlite::Result<bool> {
        Ok(self.conn().execute(
            "UPDATE takes SET status = 'canceled', error = '' WHERE id = ?1 AND status IN ('queued', 'running')",
            [id],
        )? > 0)
    }

    pub fn requeue_take(&self, id: &str) -> rusqlite::Result<Option<TakeRecord>> {
        let changed = self.conn().execute(
            "UPDATE takes SET status = 'queued', error = '', generation_id = NULL WHERE id = ?1",
            [id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.take(id)
    }

    pub fn adopt_take(
        &self,
        job_id: &str,
        take_id: Option<&str>,
    ) -> rusqlite::Result<Option<JobRecord>> {
        if let Some(tid) = take_id {
            let valid: Option<i64> = self
                .conn()
                .query_row(
                    "SELECT 1 FROM takes WHERE id = ?1 AND job_id = ?2 AND status = 'done'",
                    params![tid, job_id],
                    |row| row.get(0),
                )
                .optional()?;
            if valid.is_none() {
                return Ok(None);
            }
        }
        let changed = self.conn().execute(
            "UPDATE jobs SET adopted_take_id = ?2 WHERE id = ?1",
            params![job_id, take_id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        self.job(job_id)
    }

    /// Removes non-adopted, non-favorite takes of a job that already has an adopted take.
    /// Returns `(deleted_take_count, generation_file_paths_to_remove)`.
    pub fn settle_job(&mut self, job_id: &str) -> rusqlite::Result<Option<(usize, Vec<String>)>> {
        let Some(job) = self.job(job_id)? else {
            return Ok(None);
        };
        let Some(adopted_id) = job.adopted_take_id else {
            return Ok(Some((0, Vec::new())));
        };
        let tx = self.conn_mut().transaction()?;
        let mut gen_ids = Vec::new();
        let mut take_ids = Vec::new();
        for take in &job.takes {
            if take.id != adopted_id && !take.favorite && take.status != "running" {
                take_ids.push(take.id.clone());
                if let Some(gid) = take.generation_id {
                    gen_ids.push(gid);
                }
            }
        }
        for tid in &take_ids {
            tx.execute("DELETE FROM takes WHERE id = ?1", [tid])?;
        }
        let mut paths = Vec::new();
        for gid in gen_ids {
            if let Some(path) = tx
                .query_row(
                    "DELETE FROM generations WHERE id = ?1 AND favorite = 0
                     AND NOT EXISTS (SELECT 1 FROM voices v WHERE v.source_generation_id = generations.id AND v.deleted = 0)
                     AND NOT EXISTS (SELECT 1 FROM script_results s WHERE s.generation_id = generations.id)
                     RETURNING path",
                    [gid],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                paths.push(path);
            }
        }
        tx.commit()?;
        Ok(Some((take_ids.len(), paths)))
    }

    pub fn set_take_favorite(
        &self,
        take_id: &str,
        favorite: bool,
    ) -> rusqlite::Result<Option<TakeRecord>> {
        let Some(take) = self.take(take_id)? else {
            return Ok(None);
        };
        self.conn().execute(
            "UPDATE takes SET favorite = ?2 WHERE id = ?1",
            params![take_id, favorite],
        )?;
        if let Some(gid) = take.generation_id {
            self.set_favorite(gid, favorite)?;
        }
        self.take(take_id)
    }

    pub fn delete_take(&mut self, take_id: &str) -> rusqlite::Result<Option<Option<String>>> {
        let Some(take) = self.take(take_id)? else {
            return Ok(None);
        };
        let tx = self.conn_mut().transaction()?;
        tx.execute(
            "UPDATE jobs SET adopted_take_id = NULL WHERE id = ?1 AND adopted_take_id = ?2",
            params![take.job_id, take_id],
        )?;
        tx.execute("DELETE FROM takes WHERE id = ?1", [take_id])?;
        let path = if let Some(gid) = take.generation_id {
            tx.query_row(
                "DELETE FROM generations WHERE id = ?1 AND favorite = 0
                 AND NOT EXISTS (SELECT 1 FROM voices v WHERE v.source_generation_id = generations.id AND v.deleted = 0)
                 AND NOT EXISTS (SELECT 1 FROM script_results s WHERE s.generation_id = generations.id)
                 RETURNING path",
                [gid],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        } else {
            None
        };
        tx.commit()?;
        Ok(Some(path))
    }

    pub fn delete_job(&mut self, job_id: &str) -> rusqlite::Result<Option<Vec<String>>> {
        let Some(job) = self.job(job_id)? else {
            return Ok(None);
        };
        let tx = self.conn_mut().transaction()?;
        tx.execute("DELETE FROM takes WHERE job_id = ?1", [job_id])?;
        tx.execute("DELETE FROM jobs WHERE id = ?1", [job_id])?;
        let mut paths = Vec::new();
        for take in job.takes {
            if let Some(gid) = take.generation_id
                && let Some(path) = tx
                    .query_row(
                        "DELETE FROM generations WHERE id = ?1 AND favorite = 0
                         AND NOT EXISTS (SELECT 1 FROM voices v WHERE v.source_generation_id = generations.id AND v.deleted = 0)
                         AND NOT EXISTS (SELECT 1 FROM script_results s WHERE s.generation_id = generations.id)
                         RETURNING path",
                        [gid],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
            {
                paths.push(path);
            }
        }
        tx.commit()?;
        Ok(Some(paths))
    }

    pub fn queue_counts(&self) -> rusqlite::Result<(usize, usize)> {
        let queued: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM takes WHERE status = 'queued'",
            [],
            |r| r.get(0),
        )?;
        let running: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM takes WHERE status = 'running'",
            [],
            |r| r.get(0),
        )?;
        Ok((
            usize::try_from(queued).unwrap_or(0),
            usize::try_from(running).unwrap_or(0),
        ))
    }

    // ---- Queue Hold ----

    pub fn get_hold(&self) -> rusqlite::Result<Option<HoldRecord>> {
        self.conn()
            .query_row(
                "SELECT by, reason, since, until FROM queue_hold WHERE id = 1",
                [],
                |row| {
                    Ok(HoldRecord {
                        by: row.get(0)?,
                        reason: row.get(1)?,
                        since: row.get(2)?,
                        until: row.get(3)?,
                    })
                },
            )
            .optional()
    }

    pub fn set_hold(&self, hold: &HoldRecord) -> rusqlite::Result<()> {
        self.conn().execute(
            "INSERT INTO queue_hold (id, by, reason, since, until) VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET by = ?1, reason = ?2, since = ?3, until = ?4",
            params![hold.by, hold.reason, hold.since, hold.until],
        )?;
        Ok(())
    }

    pub fn clear_hold(&self) -> rusqlite::Result<()> {
        self.conn()
            .execute("DELETE FROM queue_hold WHERE id = 1", [])?;
        Ok(())
    }
}

const SELECT_JOB: &str = "SELECT id, label_id, created_at, text, voice_id, character, mode, caption,
    reference_ids, source_generation_id, dictionary_enabled, speed, silence, base_params, adopted_take_id
    FROM jobs";

const SELECT_TAKE: &str = "SELECT id, job_id, position, created_at, engine, model, preset_id, seed,
    params, status, error, generation_id, favorite
    FROM takes";

fn job_row(row: &rusqlite::Row) -> rusqlite::Result<JobRecord> {
    let refs_str: String = row.get(8)?;
    let params_str: String = row.get(13)?;
    Ok(JobRecord {
        id: row.get(0)?,
        label_id: row.get(1)?,
        created_at: row.get(2)?,
        text: row.get(3)?,
        voice_id: row.get(4)?,
        character: row.get(5)?,
        mode: row.get(6)?,
        caption: row.get(7)?,
        reference_ids: serde_json::from_str(&refs_str).unwrap_or_default(),
        source_generation_id: row.get(9)?,
        dictionary_enabled: row.get(10)?,
        speed: row.get(11)?,
        silence: row.get(12)?,
        base_params: serde_json::from_str(&params_str).unwrap_or_else(|_| serde_json::json!({})),
        adopted_take_id: row.get(14)?,
        takes: Vec::new(),
    })
}

fn take_row(row: &rusqlite::Row) -> rusqlite::Result<TakeRecord> {
    let params_str: String = row.get(8)?;
    let generation_id: Option<i64> = row.get(11)?;
    Ok(TakeRecord {
        id: row.get(0)?,
        job_id: row.get(1)?,
        position: row.get(2)?,
        created_at: row.get(3)?,
        engine: row.get(4)?,
        model: row.get(5)?,
        preset_id: row.get(6)?,
        seed: row.get(7)?,
        params: serde_json::from_str(&params_str).unwrap_or_else(|_| serde_json::json!({})),
        status: row.get(9)?,
        error: row.get(10)?,
        generation_id,
        audio_url: generation_id.map(|gid| format!("/api/generations/{gid}/audio")),
        favorite: row.get(12)?,
    })
}
