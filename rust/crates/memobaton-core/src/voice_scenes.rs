//! Provenance lives alongside the organizer's per-source watermarks.
//! Chapters may span multiple recording sources via `memory_sources`.
use super::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub(super) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS voice_evidence(
 memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
 segment_id INTEGER NOT NULL REFERENCES segments(id) ON DELETE CASCADE,
 PRIMARY KEY(memory_id,segment_id));
CREATE TABLE IF NOT EXISTS memory_sources(
 memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
 source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
 PRIMARY KEY(memory_id,source_id));
CREATE INDEX IF NOT EXISTS memory_sources_source ON memory_sources(source_id,memory_id);
CREATE INDEX IF NOT EXISTS voice_scene_window ON memories(source_id,covers_to,covers_from);
CREATE INDEX IF NOT EXISTS voice_scene_start ON memories(source_id,covers_from);
CREATE INDEX IF NOT EXISTS voice_evidence_segment ON voice_evidence(segment_id);
CREATE TABLE IF NOT EXISTS voice_todo_reviews(
 memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
 item_key TEXT NOT NULL, todo_id TEXT, reviewed_at TEXT NOT NULL, reviewed_by TEXT NOT NULL,
 PRIMARY KEY(memory_id,item_key));
CREATE TABLE IF NOT EXISTS voice_todo_rechecks(todo_id TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS voice_retry(segment_id INTEGER PRIMARY KEY REFERENCES segments(id) ON DELETE CASCADE);
DROP VIEW IF EXISTS voice_refreshable;
CREATE VIEW voice_refreshable AS
 SELECT id FROM memories m WHERE edited_at IS NULL
 AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id);
CREATE TRIGGER IF NOT EXISTS voice_skip_protected BEFORE INSERT ON voice_retry
WHEN EXISTS(SELECT 1 FROM voice_evidence e WHERE e.segment_id=NEW.segment_id
 AND NOT EXISTS(SELECT 1 FROM voice_refreshable WHERE id=e.memory_id))
BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS voice_clear_protected AFTER UPDATE OF details,edited_at ON memories
WHEN NOT EXISTS(SELECT 1 FROM voice_refreshable WHERE id=NEW.id)
BEGIN
 DELETE FROM voice_retry WHERE segment_id IN (SELECT segment_id FROM voice_evidence WHERE memory_id=NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS voice_drop_deleted_retry AFTER INSERT ON memory_deletions BEGIN
 DELETE FROM voice_retry WHERE segment_id IN (SELECT segment_id FROM voice_evidence WHERE memory_id=NEW.memory_id);
END;
CREATE TRIGGER IF NOT EXISTS voice_restore_retry AFTER DELETE ON memory_deletions BEGIN
 INSERT OR IGNORE INTO voice_retry SELECT e.segment_id FROM voice_evidence e
 JOIN memories m ON m.id=e.memory_id JOIN voice_refreshable v ON v.id=m.id
 WHERE m.id=OLD.memory_id AND json_extract(m.details,'$.transcript_changed')=1;
END;
DROP TRIGGER IF EXISTS voice_drop_tracked_retry;
-- Remove legacy cross-source isolation projection tables/triggers.
DROP TRIGGER IF EXISTS voice_unlink;
DROP TRIGGER IF EXISTS voice_unlink_deleted;
DROP TRIGGER IF EXISTS voice_unlink_evidence;
DROP TRIGGER IF EXISTS voice_unlink_tracked;
DROP TRIGGER IF EXISTS voice_manual;
DROP TABLE IF EXISTS voice_syntheses;
DROP TABLE IF EXISTS voice_duplicates;
-- Backfill memory_sources for existing voice chapters.
INSERT OR IGNORE INTO memory_sources(memory_id,source_id)
 SELECT DISTINCT e.memory_id,s.source_id FROM voice_evidence e JOIN segments s ON s.id=e.segment_id;
INSERT OR IGNORE INTO memory_sources(memory_id,source_id)
 SELECT id,source_id FROM memories WHERE EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id=memories.id);
-- Invalidate in the writer's transaction, even when no model is available
-- or a manual edit prevents reorganization. A scheduled rebuild alone is
-- not a correction. Replacement transcriptions use this same operation.
CREATE VIEW IF NOT EXISTS voice_invalidation AS SELECT id AS memory_id FROM memories;
-- Replace triggers atomically on existing installations. Every
-- correction advances the version, even while a previous review is pending.
SAVEPOINT refresh_voice_invalidation;
DROP TRIGGER IF EXISTS voice_invalidate;
CREATE TRIGGER voice_invalidate INSTEAD OF INSERT ON voice_invalidation BEGIN
 INSERT OR IGNORE INTO voice_todo_rechecks
 SELECT todo_id FROM voice_todo_reviews WHERE memory_id=NEW.memory_id AND todo_id IS NOT NULL;
 INSERT INTO memory_edits(memory_id,at,editor,reason,before_json)
 SELECT id,strftime('%Y-%m-%dT%H:%M:%fZ','now'),'system','转写或说话人变更',
   json_object('text',text,'title',title,'details',json(coalesce(details,'{}')))
 FROM memories WHERE id=NEW.memory_id;
 UPDATE memories SET
   text=CASE WHEN json_extract(details,'$.manual.text') OR
     (edited_at IS NOT NULL AND json_type(details,'$.manual') IS NULL)
     THEN text ELSE '转写已更正，请查看原文' END,
   title=CASE WHEN json_extract(details,'$.manual.title') THEN title END,
   details=json_patch(json_object('inferences_invalidated',json('true'),'transcript_changed',json('true')),
     json_object('segment_ids',json_extract(details,'$.segment_ids'),
       'manual',json_extract(details,'$.manual'),
       'decisions',CASE WHEN json_extract(details,'$.manual.decisions') THEN json_extract(details,'$.decisions') END,
       'my_todos',CASE WHEN json_extract(details,'$.manual.my_todos') THEN json_extract(details,'$.my_todos') END,
       'their_commitments',CASE WHEN json_extract(details,'$.manual.their_commitments') THEN json_extract(details,'$.their_commitments') END,
       'next',CASE WHEN json_extract(details,'$.manual.next') THEN json_extract(details,'$.next') END))
 WHERE id=NEW.memory_id;
END;
DROP TRIGGER IF EXISTS voice_correction;
CREATE TRIGGER voice_correction AFTER UPDATE OF text,speaker,speaker_label,speaker_confirmed ON segments
WHEN OLD.text IS NOT NEW.text OR OLD.speaker IS NOT NEW.speaker OR OLD.speaker_label IS NOT NEW.speaker_label OR OLD.speaker_confirmed IS NOT NEW.speaker_confirmed
BEGIN
 INSERT OR IGNORE INTO voice_retry VALUES(NEW.id);
END;
RELEASE refresh_voice_invalidation;
CREATE TRIGGER IF NOT EXISTS voice_segment_invalidate AFTER UPDATE OF text,speaker,speaker_label,speaker_confirmed ON segments
WHEN OLD.text IS NOT NEW.text OR OLD.speaker IS NOT NEW.speaker OR OLD.speaker_label IS NOT NEW.speaker_label OR OLD.speaker_confirmed IS NOT NEW.speaker_confirmed
BEGIN
 INSERT INTO voice_invalidation SELECT memory_id FROM voice_evidence WHERE segment_id=NEW.id;
END;
"#;

const PREVIOUS_EXCERPT_LINES: usize = 20;
const PREVIOUS_EXCERPT_MAX_CHARS: usize = 1_500;

pub(crate) struct Previous {
    pub id: i64,
    pub source_id: i64,
    pub text: String,
    pub title: Option<String>,
    pub from: String,
    pub to: String,
    pub details: Option<String>,
    pub edited_at: Option<String>,
    version: i64,
    evidence: Vec<i64>,
    excerpts: Vec<Value>,
}

impl Previous {
    pub fn context(&self) -> Value {
        let info: Value = self
            .details
            .as_deref()
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or_else(|| json!({}));
        json!({
            "title": self.title,
            "summary": self.text,
            "scene": info.get("scene").cloned().unwrap_or(Value::Null),
            "interaction": info.get("interaction").cloned().unwrap_or(Value::Null),
            "people": info.get("people").cloned().unwrap_or_else(|| json!([])),
            "topics": info.get("topics").cloned().unwrap_or_else(|| json!([])),
            "covers_from": self.from,
            "covers_to": self.to,
            "decisions": info.get("decisions").cloned().unwrap_or_else(|| json!([])),
            "my_todos": info.get("my_todos").cloned().unwrap_or_else(|| json!([])),
            "their_commitments": info.get("their_commitments").cloned().unwrap_or_else(|| json!([])),
            "next": info.get("next").cloned().unwrap_or_else(|| json!([])),
            "excerpts": self.excerpts,
        })
    }
}

impl Store {
    /// Locate the chronologically nearest prior chapter across ALL recording sources
    /// within ±6 hours of `at`. Includes manually edited chapters so merges can
    /// extend evidence/timestamps without overwriting protected manual fields.
    pub(crate) fn previous_scene(&self, at: &str) -> Result<Option<Previous>, StoreError> {
        let db = self.conn.lock().unwrap();
        let mut q = db.prepare(
            "SELECT id, source_id, text, title, covers_from, covers_to, details, edited_at,
                    (SELECT coalesce(max(id),0) FROM memory_edits WHERE memory_id=m.id),
                    max(0, julianday(?1)-julianday(covers_to), julianday(covers_from)-julianday(?1)) AS distance
             FROM memories m
             WHERE details IS NOT NULL
               AND covers_to IS NOT NULL
               AND covers_from IS NOT NULL
               AND covers_to >= strftime('%Y-%m-%dT%H:%M:%f+00:00', ?1, '-6 hours')
               AND covers_from <= strftime('%Y-%m-%dT%H:%M:%f+00:00', ?1, '+6 hours')
               AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id)
               AND EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id=m.id)
               AND NOT EXISTS(SELECT 1 FROM voice_evidence e JOIN voice_retry r USING(segment_id) WHERE e.memory_id=m.id)
             ORDER BY distance ASC, covers_to DESC, id DESC
             LIMIT 1",
        )?;
        let mut rows = q.query(params![at])?;
        let Some(r) = rows.next()? else {
            return Ok(None);
        };
        let id = r.get::<_, i64>(0)?;
        let mut prior = Previous {
            id,
            source_id: r.get(1)?,
            text: r.get(2)?,
            title: r.get(3)?,
            from: r.get(4)?,
            to: r.get(5)?,
            details: r.get(6)?,
            edited_at: r.get(7)?,
            version: r.get(8)?,
            evidence: segment_ids(&db, id)?,
            excerpts: vec![],
        };

        // Load last ~20 lines across all sources, preferring effective text (manual > revised > raw).
        let mut stmt = db.prepare(
            "SELECT s.started_at, s.ended_at, src.name,
                    coalesce(s.speaker_label, s.speaker), s.speaker_confirmed,
                    CASE
                      WHEN EXISTS(SELECT 1 FROM segment_edits ed WHERE ed.segment_id=s.id AND ed.previous_text<>ed.new_text)
                        THEN s.text
                      WHEN coalesce(sr.skipped, 0) = 1 THEN ''
                      WHEN sr.revised_text IS NOT NULL AND sr.revised_text <> '' THEN sr.revised_text
                      WHEN sr.revised_text = '' AND coalesce(sr.group_id, '') <> '' THEN ''
                      ELSE s.text
                    END AS effective_text
             FROM (
               SELECT seg.* FROM voice_evidence e
               JOIN segments seg ON seg.id = e.segment_id
               WHERE e.memory_id = ?1
               ORDER BY seg.started_at DESC, seg.id DESC
               LIMIT ?2
             ) s
             JOIN sources src ON src.id = s.source_id
             LEFT JOIN segment_revisions sr ON sr.segment_id = s.id
             ORDER BY s.started_at ASC, s.id ASC",
        )?;
        let fetched = stmt
            .query_map(params![id, PREVIOUS_EXCERPT_LINES as i64], |line| {
                Ok((
                    line.get::<_, String>(0)?,
                    line.get::<_, String>(1)?,
                    line.get::<_, String>(2)?,
                    line.get::<_, Option<String>>(3)?,
                    line.get::<_, bool>(4)?,
                    line.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        // Keep trailing lines fitting within ~1500 chars.
        let mut total = 0usize;
        let mut kept = Vec::new();
        for item in fetched.into_iter().rev() {
            let text = item.5.trim();
            if text.is_empty() {
                continue;
            }
            let len = text.chars().count();
            if !kept.is_empty() && total + len > PREVIOUS_EXCERPT_MAX_CHARS {
                break;
            }
            total += len;
            kept.push(json!({
                "from": item.0,
                "to": item.1,
                "source": item.2,
                "speaker": item.3,
                "confirmed": item.4,
                "text": text,
            }));
        }
        kept.reverse();
        prior.excerpts = kept;
        Ok(Some(prior))
    }

    pub(crate) fn voice_refreshes(&self) -> Result<BTreeMap<i64, i64>, StoreError> {
        dirty(&self.conn.lock().unwrap())
    }

    pub fn request_voice_rebuild(&self) -> Result<usize, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let db = self.conn.lock().unwrap();
        Ok(db.execute(
            "INSERT OR IGNORE INTO voice_retry SELECT e.segment_id
             FROM voice_evidence e JOIN voice_refreshable m ON m.id=e.memory_id",
            [],
        )?)
    }

    pub fn request_scene_refresh(&self, id: i64) -> Result<bool, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let db = self.conn.lock().unwrap();
        Ok(db.execute(
            "INSERT OR REPLACE INTO voice_retry SELECT e.segment_id
             FROM voice_evidence e JOIN voice_refreshable m ON m.id=e.memory_id WHERE m.id=?",
            [id],
        )? > 0)
    }

    /// Return participating recording sources for each requested memory id,
    /// filtered by the caller's read policy.
    pub fn memory_sources(
        &self,
        policy: &ReadPolicy,
        ids: &[i64],
    ) -> Result<BTreeMap<i64, Vec<(String, String)>>, StoreError> {
        if ids.is_empty() || !policy.can_read_memories {
            return Ok(BTreeMap::new());
        }
        let db = self.conn.lock().unwrap();
        if !has_table_inner(&db, "memory_sources") {
            return Ok(BTreeMap::new());
        }
        let mut stmt = db.prepare(
            "SELECT ms.memory_id, s.name, s.kind
             FROM memory_sources ms
             JOIN sources s ON s.id = ms.source_id
             WHERE ms.memory_id IN (SELECT value FROM json_each(?))
             ORDER BY ms.memory_id ASC, s.name ASC",
        )?;
        let mut out: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
        let rows = stmt.query_map([json!(ids).to_string()], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (mid, name, kind) = row?;
            if policy.allows_source(&name) {
                out.entry(mid).or_default().push((name, kind));
            }
        }
        Ok(out)
    }
}

// Zero indicates a corrected line previously skipped as noise.
pub(super) fn dirty(db: &Connection) -> Result<BTreeMap<i64, i64>, StoreError> {
    if !has_table_inner(db, "voice_retry") {
        return Ok(BTreeMap::new());
    }
    let mut stmt = db.prepare(
        "SELECT DISTINCT all_rows.segment_id, m.id FROM voice_retry r
         JOIN voice_evidence affected USING(segment_id)
         JOIN memories m ON m.id=affected.memory_id
         JOIN voice_evidence all_rows ON all_rows.memory_id=m.id
         WHERE m.edited_at IS NULL AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id)
         UNION ALL
         SELECT r.segment_id, 0 FROM voice_retry r JOIN segments s ON s.id=r.segment_id
         JOIN app_kv k ON k.key='organizer.watermarks'
         WHERE r.segment_id <= json_extract(CASE WHEN json_valid(k.value) THEN k.value ELSE '{}' END, '$.'||s.source_id)
           AND NOT EXISTS(SELECT 1 FROM voice_evidence e WHERE e.segment_id=r.segment_id)",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn protected_fields_from_prior(prior: &Previous, old: &Value) -> (bool, BTreeSet<String>) {
    if prior.edited_at.is_none() {
        return (false, BTreeSet::new());
    }
    let mut fields = BTreeSet::new();
    if let Some(manual) = old.get("manual").and_then(Value::as_object) {
        for (k, v) in manual {
            if v == &Value::Bool(true) {
                fields.insert(k.clone());
            }
        }
    } else {
        // Legacy manual edit without granular `details.manual` flags: protect title & text.
        fields.insert("text".to_string());
        fields.insert("title".to_string());
    }
    (true, fields)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn save(
    tx: &Connection,
    fallback_source: i64,
    rows: &[SegmentItem],
    drafts: &[DraftMemory],
    refresh: Option<i64>,
    previous: Option<&Previous>,
    from: Option<&str>,
    to: Option<&str>,
    now: &str,
    failpoint: BatchCommitFailpoint,
) -> Result<(usize, Vec<i64>), StoreError> {
    let conflict = || StoreError::Sqlite("原文、归属或人工修订已变化，请重新整理".into());
    let mut row_source_ids: BTreeMap<i64, i64> = BTreeMap::new();
    for row in rows {
        let src_id: Option<i64> = tx
            .query_row(
                "SELECT source_id FROM segments
                 WHERE id=? AND text=? AND speaker IS ? AND speaker_label IS ?
                   AND speaker_confirmed=? AND started_at=? AND ended_at=?",
                params![
                    row.id,
                    row.text,
                    row.speaker,
                    row.speaker_label,
                    row.speaker_confirmed,
                    row.started_at,
                    row.ended_at
                ],
                |r| r.get(0),
            )
            .optional()?;
        let Some(sid) = src_id else {
            return Err(conflict());
        };
        row_source_ids.insert(row.id, sid);
    }

    let target = refresh.filter(|v| *v > 0);
    if let Some(mid) = target {
        let count: i64 = tx.query_row(
            "SELECT count(*) FROM voice_evidence WHERE memory_id=?",
            [mid],
            |r| r.get(0),
        )?;
        if count as usize != rows.len()
            || !rows.iter().all(|s| {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id=? AND segment_id=?)",
                    params![mid, s.id],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false)
            })
        {
            return Err(conflict());
        }
        if drafts.is_empty() {
            return Err(StoreError::Sqlite("重整结果为空，原摘要已保留".into()));
        }
        tx.execute("DELETE FROM voice_evidence WHERE memory_id=?", [mid])?;
        tx.execute("DELETE FROM memory_sources WHERE memory_id=?", [mid])?;
    }
    for row in rows {
        tx.execute("DELETE FROM voice_retry WHERE segment_id=?", [row.id])?;
    }

    let mut created = 0;
    let mut changed = Vec::new();
    for (idx, draft) in drafts.iter().enumerate() {
        if failpoint == BatchCommitFailpoint::FailDraftAt(idx) {
            return Err(StoreError::Sqlite(format!(
                "injected failpoint at draft index {idx}"
            )));
        }
        let mut data: Value = draft
            .details
            .as_deref()
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or(Value::Null);
        let prev = if data["continue_previous"] == true {
            Some(previous.ok_or_else(conflict)?)
        } else {
            None
        };
        let evidence: Vec<_> = if let Some(ids) = data["segment_ids"].as_array() {
            ids.iter()
                .filter_map(|id| {
                    rows.iter()
                        .find(|row| Some(row.id) == id.as_i64())
                })
                .collect()
        } else {
            rows.iter().collect()
        };
        if evidence.is_empty() && !rows.is_empty() {
            return Err(conflict());
        }
        let start = evidence
            .iter()
            .map(|r| r.started_at.as_str())
            .chain(prev.map(|p| p.from.as_str()))
            .min()
            .or(from);
        let end = evidence
            .iter()
            .map(|r| r.ended_at.as_str())
            .chain(prev.map(|p| p.to.as_str()))
            .max()
            .or(to);

        let mid = if let Some(mid) = prev.map(|p| p.id).or(target.filter(|_| idx == 0)) {
            if let Some(prior) = prev {
                if segment_ids(tx, mid)? != prior.evidence
                    || !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM memories WHERE id=? AND text=? AND details IS ? AND covers_to=?
                         AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=memories.id)
                         AND (SELECT coalesce(max(id),0) FROM memory_edits WHERE memory_id=memories.id)=?
                         AND NOT EXISTS(SELECT 1 FROM voice_evidence e JOIN voice_retry r USING(segment_id) WHERE e.memory_id=memories.id))",
                        params![mid, prior.text, prior.details, prior.to, prior.version],
                        |r| r.get::<_, bool>(0),
                    )?
                {
                    return Err(conflict());
                }
                let old: Value =
                    serde_json::from_str(prior.details.as_deref().ok_or_else(conflict)?)
                        .map_err(|_| conflict())?;
                let snapshot = json!({"text": prior.text, "title": prior.title, "details": old});
                tx.execute(
                    "INSERT INTO memory_edits(memory_id,at,editor,reason,before_json)
                     VALUES(?,?,'system','录音续接整理',?)",
                    params![prior.id, now, snapshot.to_string()],
                )?;

                let (is_manual, protected) = protected_fields_from_prior(prior, &old);
                let final_text = if protected.contains("text") {
                    prior.text.as_str()
                } else {
                    draft.text.as_str()
                };
                let final_title = if protected.contains("title") {
                    prior.title.as_deref()
                } else {
                    draft.title.as_deref()
                };

                if let Some(obj) = data.as_object_mut() {
                    if let Some(manual) = old.get("manual") {
                        obj.insert("manual".to_string(), manual.clone());
                    }
                    for field in ["decisions", "my_todos", "their_commitments", "next"] {
                        if protected.contains(field) {
                            if let Some(val) = old.get(field) {
                                obj.insert(field.to_string(), val.clone());
                            } else {
                                obj.remove(field);
                            }
                            if field == "my_todos" {
                                if let Some(ev) = old.get("my_todo_evidence") {
                                    obj.insert("my_todo_evidence".to_string(), ev.clone());
                                } else {
                                    obj.remove("my_todo_evidence");
                                }
                            }
                        }
                    }
                }

                if !protected.contains("my_todos") && old["my_todos"] != data["my_todos"] {
                    tx.execute(
                        "INSERT OR IGNORE INTO voice_todo_rechecks SELECT todo_id
                         FROM voice_todo_reviews WHERE memory_id=? AND todo_id IS NOT NULL",
                        [mid],
                    )?;
                }
                for row in &evidence {
                    tx.execute(
                        "INSERT OR IGNORE INTO voice_evidence VALUES(?,?)",
                        params![mid, row.id],
                    )?;
                    if let Some(&sid) = row_source_ids.get(&row.id) {
                        tx.execute(
                            "INSERT OR IGNORE INTO memory_sources(memory_id,source_id) VALUES(?,?)",
                            params![mid, sid],
                        )?;
                    }
                }
                // Preserve prior primary source in memory_sources as well.
                tx.execute(
                    "INSERT OR IGNORE INTO memory_sources(memory_id,source_id) VALUES(?,?)",
                    params![mid, prior.source_id],
                )?;
                data["segment_ids"] = json!(segment_ids(tx, mid)?);
                let details = Some(data.to_string());

                let updated = if is_manual {
                    // Keep `edited_at` / `edited_by` intact on manually edited chapters.
                    tx.execute(
                        "UPDATE memories SET text=?,title=?,details=?,covers_from=?,covers_to=?
                         WHERE id=? AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=memories.id)",
                        params![final_text, final_title, details, start, end, mid],
                    )?
                } else {
                    tx.execute(
                        "UPDATE memories SET kind=?,text=?,title=?,details=?,covers_from=?,covers_to=?
                         WHERE id=? AND EXISTS(SELECT 1 FROM voice_refreshable WHERE id=memories.id)",
                        params![draft.kind, final_text, final_title, details, start, end, mid],
                    )?
                };
                if updated != 1 {
                    return Err(conflict());
                }
                mid
            } else {
                let primary_source = evidence
                    .first()
                    .and_then(|r| row_source_ids.get(&r.id).copied())
                    .unwrap_or(fallback_source);
                if tx.execute(
                    "UPDATE memories SET source_id=?,kind=?,text=?,title=?,details=?,covers_from=?,covers_to=?
                     WHERE id=? AND EXISTS(SELECT 1 FROM voice_refreshable WHERE id=memories.id)",
                    params![
                        primary_source,
                        draft.kind,
                        draft.text,
                        draft.title,
                        draft.details,
                        start,
                        end,
                        mid
                    ],
                )? != 1
                {
                    return Err(conflict());
                }
                mid
            }
        } else {
            let primary_source = evidence
                .first()
                .and_then(|r| row_source_ids.get(&r.id).copied())
                .unwrap_or(fallback_source);
            tx.execute(
                "INSERT INTO memories(source_id,created_at,kind,text,title,details,covers_from,covers_to)
                 VALUES(?,?,?,?,?,?,?,?)",
                params![
                    primary_source,
                    now,
                    draft.kind,
                    draft.text,
                    draft.title,
                    draft.details,
                    start,
                    end
                ],
            )?;
            created += 1;
            let new_mid = tx.last_insert_rowid();
            tx.execute(
                "INSERT OR IGNORE INTO memory_sources(memory_id,source_id) VALUES(?,?)",
                params![new_mid, primary_source],
            )?;
            new_mid
        };

        for row in evidence.into_iter().filter(|_| prev.is_none()) {
            tx.execute(
                "INSERT OR IGNORE INTO voice_evidence VALUES(?,?)",
                params![mid, row.id],
            )?;
            if let Some(&sid) = row_source_ids.get(&row.id) {
                tx.execute(
                    "INSERT OR IGNORE INTO memory_sources(memory_id,source_id) VALUES(?,?)",
                    params![mid, sid],
                )?;
            }
        }
        if !rows.is_empty() {
            changed.push(mid);
        }
    }
    Ok((created, changed))
}

fn segment_ids(db: &Connection, mid: i64) -> Result<Vec<i64>, StoreError> {
    let mut q = db.prepare(
        "SELECT s.id FROM voice_evidence e JOIN segments s ON e.segment_id=s.id
         WHERE e.memory_id=? ORDER BY s.started_at,s.id",
    )?;
    let ids = q
        .query_map([mid], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

fn invalidate_evidence(db: &Connection, mid: i64) -> Result<(), StoreError> {
    db.execute("INSERT INTO voice_invalidation VALUES(?)", [mid])?;
    db.execute(
        "UPDATE memories SET details=json_set(details,'$.segment_ids',json(?)),
         (covers_from,covers_to)=(SELECT min(s.started_at),max(s.ended_at)
           FROM voice_evidence e JOIN segments s ON s.id=e.segment_id WHERE e.memory_id=memories.id)
         WHERE id=?",
        params![json!(segment_ids(db, mid)?).to_string(), mid],
    )?;
    Ok(())
}

// New rows are inserted before old ones are removed, within the same transaction.
// Never assign one replacement turn to two different scenes.
pub(super) fn replace_evidence(
    db: &Connection,
    audio: i64,
    source: i64,
    first: i64,
) -> Result<(), StoreError> {
    let mut q = db.prepare(
        "SELECT DISTINCT e.memory_id FROM voice_evidence e JOIN segments s ON s.id=e.segment_id
         WHERE s.audio_id=? AND s.id<?",
    )?;
    let old = q
        .query_map(params![audio, first], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for mid in old {
        let conflict =
            || StoreError::Sqlite("conflict: 新转写无法安全对应已整理场景，保留原文".into());
        let n = db.execute(
            "INSERT OR IGNORE INTO voice_evidence(memory_id,segment_id)
             SELECT DISTINCT m.id,n.id FROM memories m JOIN voice_evidence e ON m.id=e.memory_id
             JOIN segments s ON e.segment_id=s.id JOIN segments n ON n.audio_id=s.audio_id AND n.source_id=s.source_id
             WHERE m.id=?1 AND s.source_id=?2 AND s.audio_id=?3 AND s.id<?4 AND n.id>=?4
             AND n.started_at<s.ended_at AND s.started_at<n.ended_at
             AND m.edited_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id)",
            params![mid, source, audio, first],
        )?;
        if n == 0
            || db.query_row(
                "SELECT EXISTS(SELECT 1 FROM voice_evidence a JOIN voice_evidence b USING(segment_id)
                 WHERE a.memory_id=? AND b.memory_id<>a.memory_id AND a.segment_id>=?)",
                params![mid, first],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(conflict());
        }
        db.execute(
            "DELETE FROM voice_evidence WHERE memory_id=? AND segment_id IN (SELECT id FROM segments WHERE audio_id=? AND id<?)",
            params![mid, audio, first],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO voice_retry SELECT segment_id FROM voice_evidence WHERE memory_id=? AND segment_id>=?",
            params![mid, first],
        )?;
        invalidate_evidence(db, mid)?;
    }
    Ok(())
}
