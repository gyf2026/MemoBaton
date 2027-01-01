//! Organized memory revisions and extracted commitments use the original
//! memory_edits and commitment_states tables. Never rewrite reported turns.
use super::*;

fn memory_id(args: &Value) -> Result<i64> {
    required(args, "memory_id")?
        .strip_prefix("m:")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .ok_or(Invalid("需要 m:编号"))
}
fn details(raw: Option<String>) -> Result<Value> {
    match raw {
        Some(v) => serde_json::from_str::<Value>(&v)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(corrupt),
        None => Ok(json!({})),
    }
}
// Called only after the handoff transaction revalidates the personal credential.
// Do not return history or let this operation edit titles, tasks or project links.
pub(super) fn review_summary(
    db: &Connection,
    a: &Access,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    let id = memory_id(args)?;
    if is_memory_deleted(db, id)? {
        return Err(Forbidden);
    }
    let write = tool == "review_voice_summary";
    if !args.as_object().is_some_and(|obj| {
        obj.keys().all(|key| {
            key == "memory_id"
                || (write && matches!(key.as_str(), "version" | "text" | "reviewed_transcript"))
        })
    }) || (write && args["reviewed_transcript"] != true)
    {
        return Err(Invalid("仅允许明确核对当前语音摘要"));
    }
    let (body, raw, version): (String, Option<String>, i64) = db.query_row(
        "SELECT m.text,m.details,(SELECT coalesce(max(id),0) FROM memory_edits WHERE memory_id=m.id)
         FROM memories m WHERE m.id=? AND m.kind IN ('activity','conversation','summary','observation')
         AND EXISTS(SELECT 1 FROM voice_evidence e JOIN segments s ON s.id=e.segment_id
                    WHERE e.memory_id=m.id AND s.source_id=m.source_id)",
        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).optional()?.ok_or(Forbidden)?;
    let state = details(raw)?;
    if state["transcript_changed"] != true {
        return Err(Conflict);
    }
    if !write {
        return Ok(json!({"version":version,"text":body}));
    }
    let result = edit(
        db,
        a,
        tool,
        &json!({
            "memory_id": args["memory_id"], "version": args["version"],
            "text": required(args, "text")?.trim(), "reviewed_transcript": true,
            "reason": "已核对当前转写与摘要"
        }),
    )?;
    Ok(json!({"ok":true,"version":result["version"]}))
}

pub(super) fn edit(db: &Connection, a: &Access, tool: &str, args: &Value) -> Result<Value> {
    let id = memory_id(args)?;
    if is_memory_deleted(db, id)? {
        return Err(Forbidden);
    }
    let (kind,body,title,raw):(String,String,Option<String>,Option<String>)=db.query_row(
        "SELECT kind,text,title,details FROM memories WHERE id=? AND kind IN ('activity','conversation','summary','observation')",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?.ok_or(Forbidden)?;
    let before = json!({"text":body,"title":title,"details":details(raw)?});
    let version: i64 = db.query_row(
        "SELECT coalesce(max(id),0) FROM memory_edits WHERE memory_id=?",
        [id],
        |r| r.get(0),
    )?;
    if tool == "memory_history" {
        let mut stmt=db.prepare("SELECT id,at,editor,reason,before_json FROM memory_edits WHERE memory_id=? AND id<? ORDER BY id DESC LIMIT ?")?;
        let n = limit(args)?;
        let mut rows = stmt.query(params![
            id,
            args["before_edit_id"].as_i64().unwrap_or(i64::MAX),
            n + 1
        ])?;
        let mut edits = vec![];
        while let Some(r) = rows.next()? {
            let snapshot: Value =
                serde_json::from_str(&r.get::<_, String>(4)?).map_err(|_| corrupt())?;
            edits.push(json!({"id":r.get::<_,i64>(0)?,"at":r.get::<_,String>(1)?,"editor":r.get::<_,String>(2)?,"reason":r.get::<_,String>(3)?,"before":snapshot}));
        }
        let more = edits.len() > n;
        edits.truncate(n);
        return Ok(
            json!({"version":version,"current":before,"edits":edits,"has_more":more,"next_before_edit_id":if more{edits[n-1]["id"].clone()}else{Value::Null}}),
        );
    }
    if args["version"].as_i64() != Some(version) {
        return Err(Conflict);
    }
    let (mut after, reason) = if tool == "revert_memory" {
        if args["confirm"] != true {
            return Err(Invalid("须由用户确认回退"));
        }
        let edit = args["edit_id"].as_i64().ok_or(Invalid("缺少编辑编号"))?;
        let snapshot: String = db
            .query_row(
                "SELECT before_json FROM memory_edits WHERE memory_id=? AND id=?",
                params![id, edit],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Invalid("无此版本"))?;
        (
            serde_json::from_str(&snapshot).map_err(|_| corrupt())?,
            format!("恢复到编辑 {edit} 之前"),
        )
    } else {
        let reason = required(args, "reason")?.to_owned();
        let mut after = before.clone();
        if args.get("text").is_some() {
            after["text"] = json!(required(args, "text")?);
        }
        if let Some(title) = text(args, "title")? {
            after["title"] = json!(title);
        }
        for key in ["decisions", "my_todos", "their_commitments", "next_steps"] {
            let Some(value) = args.get(key) else { continue };
            if (kind == "activity") != (key == "next_steps") {
                return Err(Invalid("事项类别与记忆类型不符"));
            }
            if !value.as_array().is_some_and(|v| {
                v.len() <= 200
                    && v.iter().all(|x| {
                        x.as_str()
                            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 8192)
                    })
            }) {
                return Err(Invalid("无效事项列表"));
            }
            // An edited list no longer has the original model's positional evidence.
            if key == "my_todos" && after["details"][key] != *value {
                if let Some(details) = after["details"].as_object_mut() {
                    details.remove("my_todo_evidence");
                }
            }
            after["details"][if key == "next_steps" { "next" } else { key }] = value.clone();
        }
        (after, reason)
    };
    // Require an explicit review of the body displayed at this version.
    // A revert, a title edit or a stale form cannot acknowledge new evidence.
    let reviewed = matches!(tool, "update_memory" | "review_voice_summary") && args["reviewed_transcript"] == true;
    if reviewed {
        required(args, "text")?;
        if before["details"]["transcript_changed"] != true {
            return Err(Conflict);
        }
        if required(&after, "text")?.trim() == "转写已更正，请查看原文" {
            return Err(Invalid("请先核对并填写正文"));
        }
    } else if after == before {
        return Err(Invalid("没有修改内容"));
    }
    if !after["details"].is_object() || !(after["title"].is_null() || after["title"].is_string()) {
        return Err(corrupt());
    }
    let voice = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id=?)",
        [id],
        |r| r.get::<_, bool>(0),
    )?;
    if reviewed && !voice {
        return Err(Conflict);
    }
    if voice {
        // A form may post all its fields. Only changed lists are manual.
        // Reverting to a historical snapshot must not re-certify old evidence.
        let reverted = tool == "revert_memory";
        if !reverted {
            for field in ["text", "title"] {
                if after[field] != before[field] {
                    after["details"]["manual"][field] = json!(true);
                }
            }
            for field in CATEGORIES {
                if after["details"][field] != before["details"][field] {
                    after["details"]["manual"][field] = json!(true);
                }
            }
        }
        if reverted || after["text"] != before["text"] {
            let d = &mut after["details"];
            for field in CATEGORIES {
                if d["manual"][field] != true {
                    d.as_object_mut().unwrap().remove(field);
                }
            }
            for field in [
                "my_todo_evidence",
                "polished_transcript",
                "transcript_corrections",
                "speaker_inferences",
            ] {
                d.as_object_mut().unwrap().remove(field);
            }
            // Old snapshots may refer to a replaced or split transcript.
            if reverted {
                d["segment_ids"] = before["details"]["segment_ids"].clone();
                // Only the current transcript can require a new review.
                d.as_object_mut().unwrap().remove("transcript_changed");
            }
            d["inferences_invalidated"] = json!(true);
            if before["details"]["transcript_changed"] == true {
                d["transcript_changed"] = json!(true);
            }
            if d["manual"]["title"] != true {
                after["title"] = Value::Null;
            }
        }
        if reviewed {
            after["details"]["manual"]["text"] = json!(true);
            let fields = after["details"].as_object_mut().unwrap();
            fields.remove("transcript_changed");
            fields.remove("inferences_invalidated");
        }
        if (tool != "review_voice_summary" && after["text"] != before["text"])
            || after["details"]["my_todos"] != before["details"]["my_todos"]
        {
            db.execute(
                "INSERT OR IGNORE INTO voice_todo_rechecks
                SELECT todo_id FROM voice_todo_reviews WHERE memory_id=? AND todo_id IS NOT NULL",
                [id],
            )?;
        }
    }
    let now = to_iso(Utc::now());
    db.execute(
        "INSERT INTO memory_edits(memory_id,at,editor,reason,before_json) VALUES(?,?,?,?,?)",
        params![id, now, a.principal.name, reason, before.to_string()],
    )?;
    let revision = db.last_insert_rowid();
    db.execute(
        "UPDATE memories SET text=?,title=?,details=?,edited_at=?,edited_by=? WHERE id=?",
        params![
            required(&after, "text")?,
            text(&after, "title")?,
            after["details"].to_string(),
            now,
            a.principal.name,
            id
        ],
    )?;
    Ok(json!({"memory_id":args["memory_id"],"version":revision,"current":after}))
}

const CATEGORIES: [&str; 4] = ["my_todos", "their_commitments", "decisions", "next"];
pub(super) fn commitments(db: &Connection, a: &Access, tool: &str, args: &Value) -> Result<Value> {
    let update = tool == "set_commitment_done";
    let mid = if update { Some(memory_id(args)?) } else { None };
    let category = text(args, "category")?.unwrap_or("");
    let status = text(args, "status")?.unwrap_or("all");
    if ((update || !category.is_empty()) && !CATEGORIES.contains(&category))
        || !matches!(status, "open" | "done" | "all")
    {
        return Err(Invalid("事项类别或状态无效"));
    }
    let n = limit(args)?;
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let has_mem_del = projects::has_table(db, "memory_deletions")?;
    let mem_del_sql = if has_mem_del {
        "AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id=m.id)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT m.id,m.kind,m.details,s.name,m.created_at FROM memories m JOIN sources s ON m.source_id=s.id
        WHERE m.details IS NOT NULL AND (?1 IS NULL OR m.id=?1) AND (?2 IS NULL OR s.name IN (SELECT value FROM json_each(?2)))
        AND (?3 IS NULL OR s.name=?3) AND m.kind IN ('activity','summary','conversation','observation') {mem_del_sql} ORDER BY m.created_at DESC,m.id DESC"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut state = db.prepare(
        "SELECT done FROM commitment_states WHERE memory_id=? AND category=? AND item_key=?",
    )?;
    let mut rows = stmt.query(params![mid, a.sources, text(args, "source")?])?;
    let (mut open, mut done, mut matched) = (0, 0, 0usize);
    let mut items = vec![];
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let kind: String = r.get(1)?;
        let d = details(r.get(2)?)?;
        for cat in CATEGORIES {
            if (!category.is_empty() && category != cat) || (cat == "next" && kind != "activity") {
                continue;
            }
            // Draft suggestions must not leak via the older commitments tool.
            if cat == "my_todos" && d["my_todo_evidence"].is_array() && !a.principal.all_projects() {
                continue;
            }
            let mut seen = std::collections::HashSet::new();
            for value in d[cat].as_array().into_iter().flatten() {
                let Some(body) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let key = &hash_token(body)[..16];
                if !seen.insert(key.to_string()) {
                    continue;
                }
                if update {
                    if args["item_key"] != key {
                        continue;
                    }
                    let value = args["done"].as_bool().ok_or(Invalid("需要 done"))?;
                    db.execute("INSERT INTO commitment_states(memory_id,category,item_key,done,updated_at,updated_by) VALUES(?,?,?,?,?,?)
                      ON CONFLICT(memory_id,category,item_key) DO UPDATE SET done=excluded.done,updated_at=excluded.updated_at,updated_by=excluded.updated_by WHERE done<>excluded.done",
                      params![id,cat,key,value,to_iso(Utc::now()),a.source])?;
                    return Ok(
                        json!({"memory_id":args["memory_id"],"category":cat,"item_key":key,"done":value}),
                    );
                }
                let is_done = state
                    .query_row(params![id, cat, key], |r| r.get::<_, bool>(0))
                    .optional()?
                    .unwrap_or(false);
                if is_done {
                    done += 1;
                } else {
                    open += 1;
                }
                if (status == "open" && is_done) || (status == "done" && !is_done) {
                    continue;
                }
                matched += 1;
                if matched <= offset || items.len() >= n {
                    continue;
                }
                items.push(json!({"memory_id":format!("m:{id}"),"category":cat,"item_key":key,"text":body,"done":is_done,"source":r.get::<_,String>(3)?,"time":r.get::<_,String>(4)?}));
            }
        }
    }
    if update {
        return Err(Forbidden);
    }
    let next = offset.saturating_add(n);
    Ok(
        json!({"items":items,"counts":{"open":open,"done":done},"has_more":matched>next,"next_offset":(matched>next).then_some(next)}),
    )
}

pub(super) fn sources(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let n = limit(args)?;
    let offset = args["offset"].as_u64().unwrap_or(0).min(i32::MAX as u64);
    let mut stmt = db.prepare(
        "WITH records AS (
        SELECT source_id,created_at AS at,1 AS memory FROM memories
        UNION ALL SELECT source_id,started_at,0 FROM segments
    ) SELECT s.name,s.kind,sum(memory),count(*)-sum(memory),max(at) FROM records r
        JOIN sources s ON s.id=r.source_id WHERE (?1 IS NULL OR julianday(at)>=julianday(?1))
        AND (?2 IS NULL OR s.name IN (SELECT value FROM json_each(?2)))
        GROUP BY s.id ORDER BY count(*) DESC,s.name LIMIT ?3 OFFSET ?4",
    )?;
    let mut items=stmt.query_map(params![timestamp(args,"since")?,a.sources,n+1,offset],|r|Ok(json!({
        "name":r.get::<_,String>(0)?,"kind":r.get::<_,String>(1)?,"memories":r.get::<_,i64>(2)?,
        "segments":r.get::<_,i64>(3)?,"last":r.get::<_,String>(4)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let more = items.len() > n;
    items.truncate(n);
    Ok(json!({"items":items,"has_more":more,"next_offset":more.then_some(offset+n as u64)}))
}

pub(super) fn review(db: &Connection, a: &Access, tool: &str, args: &Value) -> Result<Value> {
    let id = required(args, "fact_id")?;
    let sql="SELECT f.id,f.material_id,f.type,f.topic_key,f.condition_key,f.statement,f.event_at,m.source,f.state,f.version,f.reported_statement
          FROM agent_current_facts f JOIN agent_materials m ON m.id=f.material_id WHERE f.id=? AND m.scope=?";
    let old = db
        .query_row(sql, params![id, a.scope], fact)
        .optional()?
        .ok_or(Forbidden)?;
    let source = old["source"].as_str().ok_or_else(corrupt)?;
    if !a.can_see(source) {
        return Err(Forbidden);
    }
    let version = old["version"].as_i64().ok_or_else(corrupt)?;
    if args["version"].as_i64() != Some(version) {
        return Err(Conflict);
    }
    let (statement, state, reason) = if tool == "confirm_fact" {
        if args["confirm"] != true {
            return Err(Invalid("请先向用户确认审核操作"));
        }
        if !a.principal.is_owner() && old["state"] != "proposed" {
            return Err(Forbidden);
        }
        let state = match text(args, "action")?.unwrap_or("confirm") {
            "confirm" => "confirmed",
            "reject" => "retracted",
            _ => return Err(Invalid("无效审核动作")),
        };
        (
            required(&old, "statement")?,
            state,
            text(args, "note")?.unwrap_or(""),
        )
    } else {
        if !a.principal.is_owner() && (old["state"] != "proposed" || source != a.source) {
            return Err(Forbidden);
        }
        if args.get("state").is_some()
            || args.get("due_at").is_some()
            || args.get("sensitivity").is_some()
        {
            return Err(Invalid("只支持修订正文"));
        }
        (
            required(args, "statement")?,
            required(&old, "state")?,
            required(args, "reason")?,
        )
    };
    if old["statement"] == statement && old["state"] == state {
        return Ok(json!({"fact":old,"changed":false}));
    }
    let now = to_iso(Utc::now());
    db.execute("INSERT INTO agent_fact_edits(fact_id,version,actor,at,reason,statement,state) VALUES(?,?,?,?,?,?,?)",
        params![id,version+1,a.source,now,reason,statement,state])?;
    db.execute("INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,digest,at)
       VALUES(?,?,?,?,?,?,'',?,?)",params![generate_uuid_v4(),a.scope,source,tool,id,version+1,hash_token(&args.to_string()),now])?;
    let updated = db.query_row(sql, params![id, a.scope], fact)?;
    Ok(json!({"fact":updated,"changed":true}))
}
