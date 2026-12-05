//! `SQLite` operations for per-label multiple scripts and card-to-job bindings.

use std::collections::HashMap;

use rusqlite::{OptionalExtension, params};
use serde::Serialize;

use crate::db::{Db, now};

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ScriptSummary {
    pub id: String,
    pub label_id: String,
    pub title: String,
    pub revision: i64,
    pub card_count: usize,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug)]
pub struct StoredScript {
    pub id: String,
    pub label_id: String,
    pub title: String,
    pub revision: i64,
    pub doc: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug)]
pub struct CardJobLink {
    pub job_id: String,
    pub signature: String,
}

impl Db {
    pub fn list_scripts(&self, label_id: Option<&str>) -> rusqlite::Result<Vec<ScriptSummary>> {
        let rows: Vec<StoredScript> = if let Some(label) = label_id {
            let mut stmt = self.conn().prepare(
                "SELECT id, label_id, title, revision, doc, created_at, updated_at
                 FROM scripts WHERE label_id = ?1 ORDER BY updated_at DESC, created_at DESC",
            )?;
            stmt.query_map([label], stored_script_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let mut stmt = self.conn().prepare(
                "SELECT id, label_id, title, revision, doc, created_at, updated_at
                 FROM scripts ORDER BY updated_at DESC, created_at DESC",
            )?;
            stmt.query_map([], stored_script_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows
            .into_iter()
            .map(|row| {
                let card_count = serde_json::from_str::<crate::script::Script>(&row.doc)
                    .map_or(0, |s| s.cards.len());
                ScriptSummary {
                    id: row.id,
                    label_id: row.label_id,
                    title: row.title,
                    revision: row.revision,
                    card_count,
                    created_at: row.created_at,
                    updated_at: row.updated_at,
                }
            })
            .collect())
    }

    pub fn get_script_by_id(&self, id: &str) -> rusqlite::Result<Option<StoredScript>> {
        self.conn()
            .query_row(
                "SELECT id, label_id, title, revision, doc, created_at, updated_at
                 FROM scripts WHERE id = ?1",
                [id],
                stored_script_row,
            )
            .optional()
    }

    pub fn create_script(
        &self,
        label_id: &str,
        title: &str,
        doc: &str,
    ) -> rusqlite::Result<StoredScript> {
        let id = format!("scr-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let ts = now();
        self.conn().execute(
            "INSERT INTO scripts (id, label_id, title, revision, doc, created_at, updated_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6)",
            params![id, label_id, title, doc, ts, ts],
        )?;
        Ok(self.get_script_by_id(&id)?.expect("inserted above"))
    }

    pub fn update_script(
        &self,
        id: &str,
        revision: i64,
        title: Option<&str>,
        doc: &str,
    ) -> rusqlite::Result<Option<StoredScript>> {
        let ts = now();
        let changed = if let Some(new_title) = title {
            self.conn().execute(
                "UPDATE scripts SET revision = revision + 1, title = ?3, doc = ?4, updated_at = ?5
                 WHERE id = ?1 AND revision = ?2",
                params![id, revision, new_title, doc, ts],
            )?
        } else {
            self.conn().execute(
                "UPDATE scripts SET revision = revision + 1, doc = ?3, updated_at = ?4
                 WHERE id = ?1 AND revision = ?2",
                params![id, revision, doc, ts],
            )?
        };
        if changed == 0 {
            return Ok(None);
        }
        self.get_script_by_id(id)
    }

    pub fn delete_script(&self, id: &str) -> rusqlite::Result<bool> {
        self.conn()
            .execute("DELETE FROM script_card_jobs WHERE script_id = ?1", [id])?;
        Ok(self
            .conn()
            .execute("DELETE FROM scripts WHERE id = ?1", [id])?
            > 0)
    }

    pub fn script_card_jobs(
        &self,
        script_id: &str,
    ) -> rusqlite::Result<HashMap<String, CardJobLink>> {
        let mut stmt = self.conn().prepare(
            "SELECT card_id, job_id, signature FROM script_card_jobs WHERE script_id = ?1",
        )?;
        stmt.query_map([script_id], |row| {
            Ok((
                row.get(0)?,
                CardJobLink {
                    job_id: row.get(1)?,
                    signature: row.get(2)?,
                },
            ))
        })?
        .collect()
    }

    pub fn set_script_card_job(
        &self,
        script_id: &str,
        card_id: &str,
        job_id: &str,
        signature: &str,
    ) -> rusqlite::Result<()> {
        self.conn().execute(
            "INSERT INTO script_card_jobs (script_id, card_id, job_id, signature)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (script_id, card_id) DO UPDATE SET job_id = ?3, signature = ?4",
            params![script_id, card_id, job_id, signature],
        )?;
        Ok(())
    }
}

fn stored_script_row(row: &rusqlite::Row) -> rusqlite::Result<StoredScript> {
    Ok(StoredScript {
        id: row.get(0)?,
        label_id: row.get(1)?,
        title: row.get(2)?,
        revision: row.get(3)?,
        doc: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}
