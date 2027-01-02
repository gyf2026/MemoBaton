//! Decoupled people notes and glossary terms for LLM reference injection.

use crate::store::{to_iso, Store, StoreError};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MAX_REFERENCE_PEOPLE: usize = 60;
pub const MAX_REFERENCE_GLOSSARY: usize = 40;
const MAX_NAME_CHARS: usize = 80;
const MAX_NOTE_CHARS: usize = 300;
const MAX_ALIASES: usize = 16;

#[derive(Debug, Clone)]
pub enum VoiceContextError {
    Invalid(String),
    Conflict(String),
    NotFound,
    Store(StoreError),
}

impl std::fmt::Display for VoiceContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VoiceContextError::Invalid(msg) => write!(f, "{msg}"),
            VoiceContextError::Conflict(msg) => write!(f, "{msg}"),
            VoiceContextError::NotFound => write!(f, "record not found"),
            VoiceContextError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for VoiceContextError {}

impl From<StoreError> for VoiceContextError {
    fn from(value: StoreError) -> Self {
        VoiceContextError::Store(value)
    }
}

impl From<rusqlite::Error> for VoiceContextError {
    fn from(value: rusqlite::Error) -> Self {
        VoiceContextError::Store(StoreError::from(value))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonNote {
    pub id: i64,
    pub name: String,
    pub aliases: Vec<String>,
    pub note: String,
    pub confirmed: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpsertPersonInput {
    #[serde(default)]
    pub id: Option<i64>,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub confirmed: Option<bool>,
    #[serde(default)]
    pub previous_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GlossaryTerm {
    pub id: i64,
    pub term: String,
    pub aliases: Vec<String>,
    pub note: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpsertGlossaryInput {
    #[serde(default)]
    pub id: Option<i64>,
    pub term: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub note: String,
}

pub fn ensure_schema(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS people_notes (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            aliases_json TEXT NOT NULL DEFAULT '[]',
            note TEXT NOT NULL DEFAULT '',
            confirmed INTEGER NOT NULL DEFAULT 1,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS glossary_terms (
            id INTEGER PRIMARY KEY,
            term TEXT NOT NULL UNIQUE,
            aliases_json TEXT NOT NULL DEFAULT '[]',
            note TEXT NOT NULL DEFAULT '',
            updated_at TEXT NOT NULL
        );",
    )
    .map_err(StoreError::from)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        [name],
        |_| Ok(()),
    )
    .optional()
    .map(|opt| opt.is_some())
    .map_err(StoreError::from)
}

fn normalize_label(raw: &str, field: &str) -> Result<String, VoiceContextError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(VoiceContextError::Invalid(format!("{field} 不能为空")));
    }
    if trimmed.chars().count() > MAX_NAME_CHARS {
        return Err(VoiceContextError::Invalid(format!(
            "{field} 不能超过 {MAX_NAME_CHARS} 个字符"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(VoiceContextError::Invalid(format!("{field} 不能包含控制字符")));
    }
    Ok(trimmed.to_string())
}

fn normalize_aliases(primary: &str, aliases: &[String]) -> Result<Vec<String>, VoiceContextError> {
    let primary_lower = primary.to_lowercase();
    let mut seen = HashSet::new();
    seen.insert(primary_lower);
    let mut out = Vec::new();
    for raw in aliases {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_NAME_CHARS {
            return Err(VoiceContextError::Invalid(format!(
                "别名不能超过 {MAX_NAME_CHARS} 个字符"
            )));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(VoiceContextError::Invalid("别名不能包含控制字符".into()));
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
            if out.len() >= MAX_ALIASES {
                break;
            }
        }
    }
    Ok(out)
}

fn normalize_note(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(MAX_NOTE_CHARS)
        .collect();
    cleaned.trim().to_string()
}

fn parse_aliases(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn map_unique_err(err: rusqlite::Error, label: &str) -> VoiceContextError {
    if matches!(
        err,
        rusqlite::Error::SqliteFailure(ref f, _)
            if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    ) {
        VoiceContextError::Conflict(format!("已存在同名记录：{label}"))
    } else {
        VoiceContextError::from(err)
    }
}

pub fn list_people(store: &Store) -> Result<Vec<PersonNote>, StoreError> {
    store.with_conn(|conn| {
        if !table_exists(conn, "people_notes")? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT id, name, aliases_json, note, confirmed, updated_at
             FROM people_notes
             ORDER BY confirmed DESC, updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let aliases_raw: String = r.get(2)?;
            let confirmed_i64: i64 = r.get(4)?;
            Ok(PersonNote {
                id: r.get(0)?,
                name: r.get(1)?,
                aliases: parse_aliases(&aliases_raw),
                note: r.get(3)?,
                confirmed: confirmed_i64 != 0,
                updated_at: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(StoreError::from)
    })
}

/// Ensure a `people_notes` row exists for `raw_name` (case-insensitive check)
/// within the caller's existing transaction/connection.
pub fn ensure_person_exists_in_tx(conn: &Connection, raw_name: &str) -> Result<(), StoreError> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_NAME_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Ok(());
    }
    ensure_schema(conn)?;
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM people_notes WHERE LOWER(name) = LOWER(?1) LIMIT 1",
            [trimmed],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !exists {
        let now = to_iso(Utc::now());
        conn.execute(
            "INSERT OR IGNORE INTO people_notes(name, aliases_json, note, confirmed, updated_at)
             VALUES (?1, '[]', '', 1, ?2)",
            params![trimmed, now],
        )?;
    }
    Ok(())
}

pub fn upsert_person(store: &Store, input: UpsertPersonInput) -> Result<PersonNote, VoiceContextError> {
    if store.read_only {
        return Err(StoreError::ReadOnly.into());
    }
    let name = normalize_label(&input.name, "人物名称")?;
    let aliases = normalize_aliases(&name, &input.aliases)?;
    let aliases_json =
        serde_json::to_string(&aliases).map_err(|e| StoreError::Sqlite(e.to_string()))?;
    let note = normalize_note(&input.note);
    let confirmed = input.confirmed.unwrap_or(true);
    let previous_name_input = input
        .previous_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let now = to_iso(Utc::now());

    store
        .with_conn_mut(|conn| {
            ensure_schema(conn)?;
            let tx = conn.transaction()?;
            let mut old_name: Option<String> = None;
            let row_id = if let Some(id) = input.id {
                old_name = tx
                    .query_row("SELECT name FROM people_notes WHERE id=?1", [id], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?;
                if old_name.is_none() {
                    return Ok(Err(VoiceContextError::NotFound));
                }
                match tx.execute(
                    "UPDATE people_notes
                     SET name=?1, aliases_json=?2, note=?3, confirmed=?4, updated_at=?5
                     WHERE id=?6",
                    params![name, aliases_json, note, i64::from(confirmed), now, id],
                ) {
                    Ok(_) => id,
                    Err(e) => return Ok(Err(map_unique_err(e, &name))),
                }
            } else {
                tx.execute(
                    "INSERT INTO people_notes(name, aliases_json, note, confirmed, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(name) DO UPDATE SET
                       aliases_json=excluded.aliases_json,
                       note=excluded.note,
                       confirmed=excluded.confirmed,
                       updated_at=excluded.updated_at",
                    params![name, aliases_json, note, i64::from(confirmed), now],
                )?;
                tx.query_row(
                    "SELECT id FROM people_notes WHERE name=?1",
                    [&name],
                    |r| r.get::<_, i64>(0),
                )?
            };

            let rename_from = old_name
                .as_deref()
                .filter(|s| *s != name.as_str())
                .or_else(|| previous_name_input.as_deref().filter(|s| *s != name.as_str()));
            if let Some(from) = rename_from {
                if table_exists(&tx, "voiceprint_profiles")? {
                    let from_id: Option<String> = tx
                        .query_row(
                            "SELECT id FROM voiceprint_profiles WHERE label = ?1 LIMIT 1",
                            [from],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(vp_id) = from_id {
                        let conflict: bool = tx
                            .query_row(
                                "SELECT 1 FROM voiceprint_profiles WHERE label = ?1 AND id <> ?2 LIMIT 1",
                                params![name, vp_id],
                                |_| Ok(()),
                            )
                            .optional()?
                            .is_some();
                        if conflict {
                            return Ok(Err(VoiceContextError::Conflict(format!(
                                "已存在同名声纹档案：{name}"
                            ))));
                        }
                        tx.execute(
                            "UPDATE voiceprint_profiles SET label = ?1, updated_at = ?2 WHERE id = ?3",
                            params![name, now, vp_id],
                        )?;
                    }
                }
            }

            tx.commit()?;
            Ok(Ok(PersonNote {
                id: row_id,
                name,
                aliases,
                note,
                confirmed,
                updated_at: now,
            }))
        })
        .map_err(VoiceContextError::from)?
}

pub fn delete_person(store: &Store, id: i64) -> Result<bool, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    store.with_conn_mut(|conn| {
        if !table_exists(conn, "people_notes")? {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let name: Option<String> = tx
            .query_row("SELECT name FROM people_notes WHERE id=?1", [id], |r| r.get(0))
            .optional()?;
        let Some(name) = name else {
            return Ok(false);
        };
        let changed = tx.execute("DELETE FROM people_notes WHERE id=?1", [id])?;
        if changed > 0 {
            crate::center_sync::record_tombstone_tx(&tx, "person", &name)?;
        }
        tx.commit()?;
        Ok(changed > 0)
    })
}

pub fn list_glossary(store: &Store) -> Result<Vec<GlossaryTerm>, StoreError> {
    store.with_conn(|conn| {
        if !table_exists(conn, "glossary_terms")? {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT id, term, aliases_json, note, updated_at
             FROM glossary_terms
             ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let aliases_raw: String = r.get(2)?;
            Ok(GlossaryTerm {
                id: r.get(0)?,
                term: r.get(1)?,
                aliases: parse_aliases(&aliases_raw),
                note: r.get(3)?,
                updated_at: r.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(StoreError::from)
    })
}

pub fn upsert_glossary(
    store: &Store,
    input: UpsertGlossaryInput,
) -> Result<GlossaryTerm, VoiceContextError> {
    if store.read_only {
        return Err(StoreError::ReadOnly.into());
    }
    let term = normalize_label(&input.term, "专名术语")?;
    let aliases = normalize_aliases(&term, &input.aliases)?;
    let aliases_json =
        serde_json::to_string(&aliases).map_err(|e| StoreError::Sqlite(e.to_string()))?;
    let note = normalize_note(&input.note);
    let now = to_iso(Utc::now());

    store
        .with_conn_mut(|conn| {
            ensure_schema(conn)?;
            let row_id = if let Some(id) = input.id {
                let updated = match conn.execute(
                    "UPDATE glossary_terms
                     SET term=?1, aliases_json=?2, note=?3, updated_at=?4
                     WHERE id=?5",
                    params![term, aliases_json, note, now, id],
                ) {
                    Ok(n) => n,
                    Err(e) => return Ok(Err(map_unique_err(e, &term))),
                };
                if updated == 0 {
                    return Ok(Err(VoiceContextError::NotFound));
                }
                id
            } else {
                conn.execute(
                    "INSERT INTO glossary_terms(term, aliases_json, note, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(term) DO UPDATE SET
                       aliases_json=excluded.aliases_json,
                       note=excluded.note,
                       updated_at=excluded.updated_at",
                    params![term, aliases_json, note, now],
                )?;
                conn.query_row(
                    "SELECT id FROM glossary_terms WHERE term=?1",
                    [&term],
                    |r| r.get::<_, i64>(0),
                )?
            };
            Ok(Ok(GlossaryTerm {
                id: row_id,
                term,
                aliases,
                note,
                updated_at: now,
            }))
        })
        .map_err(VoiceContextError::from)?
}

pub fn delete_glossary(store: &Store, id: i64) -> Result<bool, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    store.with_conn_mut(|conn| {
        if !table_exists(conn, "glossary_terms")? {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let term: Option<String> = tx
            .query_row("SELECT term FROM glossary_terms WHERE id=?1", [id], |r| r.get(0))
            .optional()?;
        let Some(term) = term else {
            return Ok(false);
        };
        let changed = tx.execute("DELETE FROM glossary_terms WHERE id=?1", [id])?;
        if changed > 0 {
            crate::center_sync::record_tombstone_tx(&tx, "glossary", &term)?;
        }
        tx.commit()?;
        Ok(changed > 0)
    })
}

struct PersonCandidate {
    name: String,
    aliases: Vec<String>,
    note: String,
    confirmed: bool,
    from_voiceprint_only: bool,
    priority_bucket: u8,
    line: String,
}

fn format_person_line(
    name: &str,
    aliases: &[String],
    note: &str,
    confirmed: bool,
    from_voiceprint_only: bool,
) -> String {
    let mut meta = Vec::new();
    if from_voiceprint_only {
        meta.push("已注册声纹".to_string());
    }
    if !aliases.is_empty() {
        meta.push(format!("别名：{}", aliases.join("、")));
    }
    if !note.is_empty() {
        meta.push(format!("备注：{note}"));
    }
    let tag = if confirmed { "" } else { " [待确认]" };
    if meta.is_empty() {
        format!("- {name}{tag}")
    } else {
        format!("- {name}{tag}（{}）", meta.join("；"))
    }
}

fn format_glossary_line(term: &str, aliases: &[String], note: &str) -> String {
    let mut meta = Vec::new();
    if !aliases.is_empty() {
        meta.push(format!("别名：{}", aliases.join("、")));
    }
    if !note.is_empty() {
        meta.push(format!("说明：{note}"));
    }
    if meta.is_empty() {
        format!("- {term}")
    } else {
        format!("- {term}（{}）", meta.join("；"))
    }
}

fn is_mentioned(names: &[&str], text_lower: &str, speaker_set: &HashSet<String>) -> bool {
    for raw in names {
        let key = raw.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        if speaker_set.contains(&key) {
            return true;
        }
        if !text_lower.is_empty() && text_lower.contains(&key) {
            return true;
        }
    }
    false
}

/// Build a concise reference block of relevant people and glossary terms for LLM prompts.
/// Returns an empty string when no people, voiceprint profiles, or glossary terms are configured.
pub fn build_reference_block(store: &Store, transcript_text: &str, speakers: &[String]) -> String {
    let (people_rows, voiceprint_labels, glossary_rows) = store
        .with_conn(|conn| {
            let people = if table_exists(conn, "people_notes")? {
                let mut stmt = conn.prepare(
                    "SELECT name, aliases_json, note, confirmed
                     FROM people_notes
                     ORDER BY confirmed DESC, updated_at DESC, id DESC
                     LIMIT 200",
                )?;
                let iter = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        parse_aliases(&r.get::<_, String>(1)?),
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)? != 0,
                    ))
                })?;
                iter.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                Vec::new()
            };

            let voiceprints = if table_exists(conn, "voiceprint_profiles")? {
                let mut stmt = conn.prepare(
                    "SELECT label FROM voiceprint_profiles
                     ORDER BY updated_at DESC, id DESC
                     LIMIT 100",
                )?;
                let iter = stmt.query_map([], |r| r.get::<_, String>(0))?;
                iter.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                Vec::new()
            };

            let glossary = if table_exists(conn, "glossary_terms")? {
                let mut stmt = conn.prepare(
                    "SELECT term, aliases_json, note
                     FROM glossary_terms
                     ORDER BY updated_at DESC, id DESC
                     LIMIT 200",
                )?;
                let iter = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        parse_aliases(&r.get::<_, String>(1)?),
                        r.get::<_, String>(2)?,
                    ))
                })?;
                iter.collect::<rusqlite::Result<Vec<_>>>()?
            } else {
                Vec::new()
            };

            Ok((people, voiceprints, glossary))
        })
        .unwrap_or_default();

    if people_rows.is_empty() && voiceprint_labels.is_empty() && glossary_rows.is_empty() {
        return String::new();
    }

    let text_lower = transcript_text.to_lowercase();
    let speaker_set: HashSet<String> = speakers
        .iter()
        .map(|s| {
            let trimmed = s.trim();
            trimmed
                .strip_prefix("person:")
                .unwrap_or(trimmed)
                .trim()
                .to_lowercase()
        })
        .filter(|s| !s.is_empty())
        .collect();

    let mut known_names = HashSet::new();
    let mut person_candidates = Vec::new();
    for (name, aliases, note, confirmed) in people_rows {
        let name_trimmed = name.trim();
        if name_trimmed.is_empty() {
            continue;
        }
        known_names.insert(name_trimmed.to_lowercase());
        for a in &aliases {
            known_names.insert(a.to_lowercase());
        }
        let mut names_ref: Vec<&str> = Vec::with_capacity(1 + aliases.len());
        names_ref.push(name_trimmed);
        names_ref.extend(aliases.iter().map(String::as_str));
        let mentioned = is_mentioned(&names_ref, &text_lower, &speaker_set);
        let bucket = if mentioned {
            0
        } else if confirmed && !note.trim().is_empty() {
            1
        } else if confirmed {
            2
        } else {
            3
        };
        let line = format_person_line(name_trimmed, &aliases, &note, confirmed, false);
        person_candidates.push(PersonCandidate {
            name: name_trimmed.to_string(),
            aliases,
            note,
            confirmed,
            from_voiceprint_only: false,
            priority_bucket: bucket,
            line,
        });
    }

    for label in voiceprint_labels {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if !known_names.insert(key) {
            continue;
        }
        let mentioned = is_mentioned(&[trimmed], &text_lower, &speaker_set);
        let bucket = if mentioned { 0 } else { 2 };
        let line = format_person_line(trimmed, &[], "", true, true);
        person_candidates.push(PersonCandidate {
            name: trimmed.to_string(),
            aliases: Vec::new(),
            note: String::new(),
            confirmed: true,
            from_voiceprint_only: true,
            priority_bucket: bucket,
            line,
        });
    }

    person_candidates.sort_by_key(|c| c.priority_bucket);
    let selected_people: Vec<String> = person_candidates
        .into_iter()
        .take(MAX_REFERENCE_PEOPLE)
        .map(|c| {
            let _ = (c.name, c.aliases, c.note, c.confirmed, c.from_voiceprint_only);
            c.line
        })
        .collect();

    let mut mentioned_terms = Vec::new();
    let mut other_terms = Vec::new();
    for (term, aliases, note) in glossary_rows {
        let term_trimmed = term.trim();
        if term_trimmed.is_empty() {
            continue;
        }
        let mut names_ref: Vec<&str> = Vec::with_capacity(1 + aliases.len());
        names_ref.push(term_trimmed);
        names_ref.extend(aliases.iter().map(String::as_str));
        let line = format_glossary_line(term_trimmed, &aliases, &note);
        if is_mentioned(&names_ref, &text_lower, &speaker_set) {
            mentioned_terms.push(line);
        } else {
            other_terms.push(line);
        }
    }
    mentioned_terms.extend(other_terms);
    mentioned_terms.truncate(MAX_REFERENCE_GLOSSARY);

    let mut sections = Vec::new();
    if !selected_people.is_empty() {
        sections.push(format!("参考人物：\n{}", selected_people.join("\n")));
    }
    if !mentioned_terms.is_empty() {
        sections.push(format!("参考专名：\n{}", mentioned_terms.join("\n")));
    }
    sections.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_store() -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-voice-ctx-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = Store::open(&dir.join("test.sqlite3"), false).unwrap();
        (store, dir)
    }

    #[test]
    fn crud_people_and_glossary() {
        let (store, dir) = temp_store();
        assert!(list_people(&store).unwrap().is_empty());
        assert!(list_glossary(&store).unwrap().is_empty());
        assert_eq!(build_reference_block(&store, "hello", &[]), "");

        let p = upsert_person(
            &store,
            UpsertPersonInput {
                id: None,
                name: " 张三 ".into(),
                aliases: vec!["老张".into(), "张三".into(), "老张".into()],
                note: "研发负责人".into(),
                confirmed: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p.name, "张三");
        assert_eq!(p.aliases, vec!["老张"]);
        assert_eq!(p.note, "研发负责人");
        assert!(p.confirmed);

        // Upsert by same name updates in place
        let p2 = upsert_person(
            &store,
            UpsertPersonInput {
                id: None,
                name: "张三".into(),
                aliases: vec!["老张".into(), "San".into()],
                note: "技术VP".into(),
                confirmed: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p2.id, p.id);
        assert_eq!(p2.note, "技术VP");
        assert_eq!(list_people(&store).unwrap().len(), 1);

        // Update by id including rename
        let p3 = upsert_person(
            &store,
            UpsertPersonInput {
                id: Some(p.id),
                name: "张三丰".into(),
                aliases: vec!["老张".into()],
                note: "顾问".into(),
                confirmed: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p3.name, "张三丰");
        assert!(!p3.confirmed);

        // Glossary CRUD
        let g = upsert_glossary(
            &store,
            UpsertGlossaryInput {
                id: None,
                term: "MemoBaton".into(),
                aliases: vec!["记忆棒".into(), "MB".into()],
                note: "个人记忆中心".into(),
            },
        )
        .unwrap();
        assert_eq!(g.term, "MemoBaton");
        assert_eq!(list_glossary(&store).unwrap().len(), 1);

        // Invalid empty name rejected
        assert!(upsert_person(
            &store,
            UpsertPersonInput {
                name: "   ".into(),
                ..Default::default()
            }
        )
        .is_err());

        // Unique conflict when renaming onto existing row
        let p_other = upsert_person(
            &store,
            UpsertPersonInput {
                name: "李四".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let conflict = upsert_person(
            &store,
            UpsertPersonInput {
                id: Some(p_other.id),
                name: "张三丰".into(),
                ..Default::default()
            },
        );
        assert!(matches!(conflict, Err(VoiceContextError::Conflict(_))));

        assert!(delete_person(&store, p.id).unwrap());
        assert!(!delete_person(&store, p.id).unwrap());
        assert!(delete_glossary(&store, g.id).unwrap());
        assert!(!delete_glossary(&store, g.id).unwrap());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reference_block_prioritizes_mentions_and_includes_voiceprints() {
        let (store, dir) = temp_store();
        // Create enough people so MAX_REFERENCE_PEOPLE cap is exercised.
        for i in 0..(MAX_REFERENCE_PEOPLE + 2) {
            upsert_person(
                &store,
                UpsertPersonInput {
                    name: format!("联系人{i}"),
                    note: "普通联系人".into(),
                    confirmed: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        // Add an unconfirmed person who IS mentioned in transcript -> must still appear!
        upsert_person(
            &store,
            UpsertPersonInput {
                name: "王五".into(),
                aliases: vec!["小王".into()],
                note: "产品经理".into(),
                confirmed: Some(false),
                ..Default::default()
            },
        )
        .unwrap();

        // Insert voiceprint_profiles directly (simulating voiceprint module enabled).
        store
            .with_conn_mut(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS voiceprint_profiles (
                        id TEXT PRIMARY KEY,
                        label TEXT NOT NULL UNIQUE,
                        provider TEXT NOT NULL,
                        embedding_json TEXT NOT NULL,
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    INSERT INTO voiceprint_profiles VALUES ('vp_1', '赵六', 'mock', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                    INSERT INTO voiceprint_profiles VALUES ('vp_2', '小王', 'mock', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
                )?;
                Ok(())
            })
            .unwrap();

        upsert_glossary(
            &store,
            UpsertGlossaryInput {
                term: "SenseVoice".into(),
                aliases: vec!["森声".into()],
                note: "本地转写模型".into(),
                ..Default::default()
            },
        )
        .unwrap();
        for i in 0..42 {
            upsert_glossary(
                &store,
                UpsertGlossaryInput {
                    term: format!("术语{i}"),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        let block = build_reference_block(
            &store,
            "今天和森声团队的小王讨论方案",
            &["person:赵六".to_string()],
        );
        assert!(block.contains("王五"));
        assert!(block.contains("产品经理"));
        assert!(block.contains("赵六"));
        assert!(block.contains("已注册声纹"));
        // '小王' is already an alias of 王五, must not be duplicated as standalone voiceprint row
        assert_eq!(block.matches("- 小王").count(), 0);
        // Mentioned glossary term must be prioritized despite cap=40
        assert!(block.contains("SenseVoice"));

        // Verify caps respected
        let people_section = block.split("\n\n").next().unwrap();
        assert_eq!(people_section.lines().filter(|l| l.starts_with("- ")).count(), MAX_REFERENCE_PEOPLE);
        let glossary_section = block.split("\n\n").nth(1).unwrap();
        assert_eq!(glossary_section.lines().filter(|l| l.starts_with("- ")).count(), MAX_REFERENCE_GLOSSARY);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ensure_person_and_rename_sync_voiceprint_profile() {
        let (store, dir) = temp_store();
        store
            .with_conn_mut(|conn| {
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS voiceprint_profiles (
                        id TEXT PRIMARY KEY,
                        label TEXT NOT NULL UNIQUE,
                        provider TEXT NOT NULL,
                        embedding_json TEXT NOT NULL,
                        created_at TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    INSERT INTO voiceprint_profiles VALUES ('vp_a', 'Alice', 'mock', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                    INSERT INTO voiceprint_profiles VALUES ('vp_b', 'Bob', 'mock', '[]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
                )?;
                ensure_person_exists_in_tx(conn, " Alice ")?;
                ensure_person_exists_in_tx(conn, "alice")?;
                Ok(())
            })
            .unwrap();
        let people = list_people(&store).unwrap();
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].name, "Alice");

        // Rename by id syncs voiceprint_profiles.label.
        let updated = upsert_person(
            &store,
            UpsertPersonInput {
                id: Some(people[0].id),
                name: "Alicia".into(),
                aliases: vec!["Alice".into()],
                note: "Design lead".into(),
                confirmed: Some(true),
                previous_name: None,
            },
        )
        .unwrap();
        assert_eq!(updated.name, "Alicia");
        let vp_label: String = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT label FROM voiceprint_profiles WHERE id='vp_a'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(vp_label, "Alicia");

        // Conflict when renaming onto another existing voiceprint label.
        let conflict = upsert_person(
            &store,
            UpsertPersonInput {
                id: Some(updated.id),
                name: "Bob".into(),
                ..Default::default()
            },
        );
        assert!(matches!(conflict, Err(VoiceContextError::Conflict(_))));

        // Rename via previous_name when person note did not exist yet.
        upsert_person(
            &store,
            UpsertPersonInput {
                id: None,
                name: "Bobby".into(),
                previous_name: Some("Bob".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let bob_label: String = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT label FROM voiceprint_profiles WHERE id='vp_b'",
                    [],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(bob_label, "Bobby");

        let _ = std::fs::remove_dir_all(dir);
    }
}
