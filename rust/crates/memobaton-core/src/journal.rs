//! Project-scoped port of the dialogue index and evidence graph.
//! A session index acknowledges presence only, never completeness of turns.
use super::*;

pub(super) fn browse(db: &Connection, a: &Access, tool: &str, args: &Value) -> Result<Value> {
    let sessions = tool == "list_agent_conversations";
    let catalog = !sessions && a.project_id().is_none();
    let resolve = tool == "resolve_entity";
    if resolve && text(args, "kind")?.is_some_and(|k| k != "project") {
        return Err(Invalid("仅支持项目实体"));
    }
    if resolve {
        let name = text(args, "name")?;
        let repo = text(args, "repo")?;
        let workspace_path = text(args, "workspace_path")?;
        let device_id = text(args, "device_id")?;
        let pid = text(args, "project_id")?;
        let pq = projects::ProjectQuery {
            project_id: pid.map(str::to_owned),
            name: name.map(str::to_owned),
            repo: repo.map(str::to_owned),
            workspace_path: workspace_path.map(str::to_owned),
            device_id: device_id.map(str::to_owned),
        };
        let has_structured =
            pq.repo.is_some() || pq.workspace_path.is_some() || pq.project_id.is_some();
        let res = projects::resolve_project(db, a.principal, &pq)?;
        if res.status != "unmatched" || has_structured {
            let mut items = Vec::new();
            if let Some(ref p) = res.project {
                items.push(json!({
                    "kind": "project",
                    "project_id": p.id,
                    "name": p.id,
                    "display_name": p.display_name,
                    "project": p,
                }));
            }
            for c in &res.candidates {
                items.push(json!({
                    "kind": "project",
                    "project_id": c.id,
                    "name": c.id,
                    "display_name": c.display_name,
                    "project": c,
                }));
            }
            return Ok(json!({
                "status": res.status,
                "match_reason": res.match_reason,
                "project": res.project,
                "candidates": res.candidates,
                "items": items,
                "has_more": false,
                "next_cursor": Value::Null,
            }));
        }
        // Fallback: if not yet registered in `projects`, keep existing visible p:<id> lookup by name.
        if name.is_none_or(|s| s.trim().is_empty()) {
            return Err(Invalid("缺少必填内容"));
        }
    }
    let q = if resolve {
        required(args, "name")?
    } else {
        text(args, "query")?.unwrap_or("")
    };
    let agent_raw = text(args, "agent")?;
    let agent_resolved: Option<String> = match agent_raw.filter(|s| !s.trim().is_empty()) {
        Some(raw) => {
            Some(resolve_source_identifier(db, raw)?.unwrap_or_else(|| "agent:__none__".to_owned()))
        }
        None => None,
    };
    let agent = agent_resolved.as_deref();
    let topic = text(args, "session_id")?
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            text(args, "topic")
                .ok()
                .flatten()
                .filter(|s| !s.trim().is_empty())
        });
    let since = timestamp(args, "since")?;
    let since_us = since.as_deref().map(parse_rfc3339_us);
    let cursor = text(args, "cursor")?.unwrap_or("");
    let n = limit(args)?;
    let has_del = projects::has_table(db, "material_deletions")?;
    let del_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=agent_materials.id)"
    } else {
        ""
    };
    let use_eff_ts = has_column(db, "agent_materials", "effective_ts_us")?;
    let eff_expr = if use_eff_ts {
        "effective_ts_us"
    } else {
        "CAST((julianday(coalesce(nullif(trim(occurred_at),''), received_at)) - 2440587.5) * 86400000000.0 AS INTEGER)"
    };
    let all_np = !catalog && !resolve && a.can_read_all_non_project();
    let effective_sources: Option<String> = if !catalog && !resolve && a.non_project_memory_denied()
    {
        Some("[]".to_owned())
    } else {
        a.sources.clone()
    };
    let non_proj_scope_sql = if all_np {
        "(?5 IS NOT NULL AND substr(scope,1,2)='u:')"
    } else {
        "scope=?5"
    };
    // Group after applying both grant filters. Never reveal another user's inbox.
    let sql = format!(
        "WITH selected AS (
      SELECT rowid AS seq,{eff_expr} AS eff_ts,id,scope,source,session_id,occurred_at,received_at,
        row_number() OVER (PARTITION BY
          CASE WHEN ?1 OR ?10 THEN scope WHEN ?2 THEN source ELSE id END,
          CASE WHEN ?2 AND session_id<>'' THEN session_id ELSE CASE WHEN ?1 OR ?10 THEN scope ELSE id END END
          ORDER BY {eff_expr} DESC, rowid DESC) AS rank
      FROM agent_materials
      WHERE ((?1 AND substr(scope,1,2)='p:' AND (?3 OR 'project:'||substr(scope,3) IN (SELECT value FROM json_each(?4))))
        OR (NOT ?1 AND {non_proj_scope_sql}))
        AND (?6 IS NULL OR source IN (SELECT value FROM json_each(?6)))
        AND (?7 IS NULL OR source=?7) AND (?8 IS NULL OR session_id=?8)
        AND (?9 IS NULL OR {eff_expr}>=?9)
        {del_sql}
        AND (CASE WHEN ?10 THEN substr(scope,3)=?11
          WHEN ?1 THEN instr(lower(substr(scope,3)),lower(?11))>0
          ELSE ?11='' OR instr(lower(json_extract(turn,'$.user')),lower(?11))>0
          OR instr(lower(json_extract(turn,'$.reply')),lower(?11))>0
          OR EXISTS (SELECT 1 FROM agent_current_facts WHERE material_id=agent_materials.id AND state!='retracted' AND instr(lower(statement),lower(?11))>0) END)
    ) SELECT seq,eff_ts,id,scope,source,session_id,occurred_at,received_at FROM selected
       WHERE rank=1 AND (?12 IS NULL OR eff_ts<?12 OR (eff_ts=?12 AND seq<?13))
       ORDER BY eff_ts DESC, seq DESC LIMIT ?14"
    );
    let mut stmt = db.prepare(&sql)?;
    let (cur_ts, cur_seq): (Option<i64>, Option<i64>) = if cursor.is_empty() {
        (None, None)
    } else {
        let cur_sql = format!(
            "SELECT {eff_expr}, rowid FROM agent_materials WHERE id=?1
          AND ((?2 AND substr(scope,1,2)='p:' AND (?3 OR 'project:'||substr(scope,3) IN (SELECT value FROM json_each(?4))))
          OR (NOT ?2 AND {non_proj_scope_sql})) AND (?6 IS NULL OR source IN (SELECT value FROM json_each(?6))) {del_sql}"
        );
        let (ts, seq): (i64, i64) = db
            .query_row(
                &cur_sql,
                params![
                    cursor,
                    catalog,
                    a.principal.all_projects(),
                    json!(a.principal.scopes).to_string(),
                    a.scope,
                    effective_sources
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Invalid("无效游标"))?;
        (Some(ts), Some(seq))
    };
    let mut rows = stmt.query(params![
        catalog,
        sessions && topic.is_none(),
        a.principal.all_projects(),
        json!(a.principal.scopes).to_string(),
        a.scope,
        effective_sources,
        agent,
        topic,
        since_us,
        resolve,
        q,
        cur_ts,
        cur_seq,
        (n + 1) as i64
    ])?;
    let mut items = vec![];
    let mut more = false;
    let mut bytes = 0;
    while let Some(r) = rows.next()? {
        if items.len() == n {
            more = true;
            break;
        }
        let seq: i64 = r.get(0)?;
        let id: String = r.get(2)?;
        let scope: String = r.get(3)?;
        let src_val: String = r.get(4)?;
        let sid_val: String = r.get(5)?;
        let occurred_at: Option<String> = r.get(6)?;
        let received_at: String = r.get(7)?;
        let time_source = time_source_label(&occurred_at);
        let mut entry = json!({
            "material_id": id,
            "latest_material_id": id,
            "project_id": scope.strip_prefix("p:"),
            "agent": src_val,
            "topic": sid_val,
            "session_id": sid_val,
            "occurred_at": occurred_at,
            "received_at": received_at,
            "time_source": time_source,
        });
        if catalog || resolve {
            entry["kind"] = json!("project");
            entry["name"] = entry["project_id"].clone();
        } else if !sessions || topic.is_some() {
            let detail = evidence(db, a, &id)?;
            bytes += detail.to_string().len();
            if bytes > 1_500_000 && !items.is_empty() {
                more = true;
                break;
            }
            entry["material"] = detail;
        } else if sid_val.is_empty() {
            let first_preview = material_preview_for_rowid(db, &id, seq, 80)?;
            let latest_preview = material_preview_for_rowid(db, &id, seq, 120)?;
            let explicit_title =
                session_title_for_row_or_group(db, &scope, &src_val, "", seq, del_sql, eff_expr)?;
            let title = explicit_title
                .or_else(|| first_preview.clone())
                .unwrap_or_default();
            entry["turn_count"] = json!(1);
            entry["title"] = json!(title);
            entry["first_user_preview"] = json!(first_preview);
            entry["latest_user_preview"] = json!(latest_preview);
        } else {
            let cnt_sql = format!(
                "SELECT COUNT(*) FROM agent_materials WHERE scope=?1 AND source=?2 AND session_id=?3 {del_sql}"
            );
            let turn_count: i64 =
                db.query_row(&cnt_sql, params![scope, src_val, sid_val], |rr| rr.get(0))?;
            let first_sql = format!(
                "SELECT rowid, id FROM agent_materials WHERE scope=?1 AND source=?2 AND session_id=?3 {del_sql}
                 ORDER BY {eff_expr} ASC, rowid ASC LIMIT 1"
            );
            let latest_sql = format!(
                "SELECT rowid, id FROM agent_materials WHERE scope=?1 AND source=?2 AND session_id=?3 {del_sql}
                 ORDER BY {eff_expr} DESC, rowid DESC LIMIT 1"
            );
            let first_row: Option<(i64, String)> = db
                .query_row(&first_sql, params![scope, src_val, sid_val], |rr| {
                    Ok((rr.get(0)?, rr.get(1)?))
                })
                .optional()?;
            let latest_row: Option<(i64, String)> = db
                .query_row(&latest_sql, params![scope, src_val, sid_val], |rr| {
                    Ok((rr.get(0)?, rr.get(1)?))
                })
                .optional()?;
            let first_preview = match first_row {
                Some((fr, fid)) => material_preview_for_rowid(db, &fid, fr, 80)?,
                None => None,
            };
            let latest_preview = match latest_row {
                Some((lr, lid)) => material_preview_for_rowid(db, &lid, lr, 120)?,
                None => None,
            };
            let explicit_title =
                session_title_for_row_or_group(db, &scope, &src_val, &sid_val, seq, del_sql, eff_expr)?;
            let title = explicit_title
                .or_else(|| first_preview.clone())
                .unwrap_or_else(|| sid_val.clone());
            entry["turn_count"] = json!(turn_count);
            entry["title"] = json!(title);
            entry["first_user_preview"] = json!(first_preview);
            entry["latest_user_preview"] = json!(latest_preview);
        }
        items.push(entry);
    }
    let next = if more {
        items.last().unwrap()["material_id"].clone()
    } else {
        Value::Null
    };
    let mut out = json!({"items":items,"has_more":more,"next_cursor":next});
    if let Some(index) = args.get("client_sessions") {
        if !sessions || !a.principal.has_scope("memory:write") || !a.can_see(&a.source) {
            return Err(Forbidden);
        }
        let supplied = index
            .as_array()
            .filter(|i| i.len() <= 2000)
            .ok_or(Invalid("客户端索引最多 2000 项"))?;
        let mut missing = vec![];
        let mut seen = std::collections::HashSet::new();
        let check_sql = format!(
            "SELECT EXISTS(SELECT 1 FROM agent_materials WHERE source=? AND scope=? AND session_id=?
            AND (?4 IS NULL OR {eff_expr}>=?4) {del_sql})"
        );
        let mut check = db.prepare(&check_sql)?;
        for item in supplied {
            let sid = identifier(required(item, "session_id")?)?;
            if seen.insert(sid)
                && !check.query_row(params![a.source, a.scope, sid, since_us], |r| {
                    r.get::<_, bool>(0)
                })?
            {
                missing.push(json!({"session_id":sid}));
            }
        }
        out["client_index"] = json!({"complete":args["index_complete"]==true,"checked":seen.len(),"missing_count":missing.len(),
            "missing":missing,"source":a.source,"project_id":a.project_id(),"history_coverage":"unknown"});
    }
    Ok(out)
}

fn visible(db: &Connection, a: &Access, kind: &str, id: &str) -> Result<bool> {
    match kind {
        "material" => visible_material(db, a, id),
        "fact" => match db
            .query_row(
                "SELECT material_id FROM agent_facts WHERE id=?",
                [id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            Some(m) => visible_material(db, a, &m),
            None => Ok(false),
        },
        _ => Err(Invalid("证据类型仅支持 material 和 fact")),
    }
}
pub(super) fn link(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let (sk, si, dk, di) = (
        required(args, "src_kind")?,
        required(args, "src_id")?,
        required(args, "dst_kind")?,
        required(args, "dst_id")?,
    );
    let rel = text(args, "relation")?.unwrap_or("references").trim();
    let note = text(args, "note")?.unwrap_or("").trim();
    if (sk, si) == (dk, di)
        || rel.is_empty()
        || rel.chars().count() > 64
        || note.chars().count() > 1000
    {
        return Err(Invalid("无效证据关联"));
    }
    if !visible(db, a, sk, si)? || !visible(db, a, dk, di)? {
        return Err(Forbidden);
    }
    let id = generate_uuid_v4();
    let inserted=db.execute("INSERT INTO agent_evidence_links(id,scope,source,src_kind,src_id,dst_kind,dst_id,relation,note)
       VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(scope,source,src_kind,src_id,dst_kind,dst_id,relation) DO NOTHING",
       params![id,a.scope,a.source,sk,si,dk,di,rel,note])?;
    if inserted == 0 {
        let (old,saved):(String,String)=db.query_row("SELECT id,note FROM agent_evidence_links WHERE scope=? AND source=? AND src_kind=? AND src_id=? AND dst_kind=? AND dst_id=? AND relation=?",
           params![a.scope,a.source,sk,si,dk,di,rel],|r|Ok((r.get(0)?,r.get(1)?)))?;
        if saved != note {
            return Err(Conflict);
        }
        return Ok(json!({"link_id":old,"duplicate":true}));
    }
    db.execute("INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,digest,at)
       VALUES(?,?,?,'link_evidence',?,1,'',?,?)",params![generate_uuid_v4(),a.scope,a.source,id,hash_token(&args.to_string()),to_iso(Utc::now())])?;
    Ok(json!({"link_id":id,"duplicate":false}))
}

pub(super) fn visible_change(db: &Connection, a: &Access, op: &str, id: &str) -> Result<bool> {
    match op {
        "report" => visible_material(db, a, id),
        "delete_material" | "restore_material" => Ok(a.principal.is_owner()),
        "confirm_fact" | "update_fact" | "delete_fact" => visible(db, a, "fact", id),
        "link_evidence" => {
            let row: Option<(String, String, String, String)> = if a.can_read_all_non_project() {
                db.query_row(
                    "SELECT src_kind,src_id,dst_kind,dst_id FROM agent_evidence_links WHERE substr(scope,1,2)='u:' AND id=?",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
            } else {
                db.query_row(
                    "SELECT src_kind,src_id,dst_kind,dst_id FROM agent_evidence_links WHERE scope=? AND id=?",
                    params![a.scope, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
            };
            match row {
                Some((sk, si, dk, di)) => {
                    Ok(visible(db, a, &sk, &si)? && visible(db, a, &dk, &di)?)
                }
                None => Ok(false),
            }
        }
        _ => visible_todo(db, a, id),
    }
}
pub(super) fn linked(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let kind = required(args, "kind")?;
    let id = required(args, "id")?;
    if !visible(db, a, kind, id)? {
        return Err(Forbidden);
    }
    let mut stmt = db.prepare(
        "SELECT id,source,src_kind,src_id,dst_kind,dst_id,relation,note FROM agent_evidence_links
        WHERE scope=?1 AND ((src_kind=?2 AND src_id=?3) OR (dst_kind=?2 AND dst_id=?3))
        AND (?4 IS NULL OR source IN (SELECT value FROM json_each(?4))) ORDER BY rowid",
    )?;
    let mut rows = stmt.query(params![a.scope, kind, id, a.sources])?;
    let mut items = vec![];
    let mut cursor = text(args, "cursor")?.unwrap_or("");
    let n = limit(args)?;
    let mut more = false;
    while let Some(r) = rows.next()? {
        let key: String = r.get(0)?;
        if !visible_change(db, a, "link_evidence", &key)? {
            continue;
        }
        if !cursor.is_empty() {
            if key == cursor {
                cursor = "";
            }
            continue;
        }
        if items.len() == n {
            more = true;
            break;
        }
        items.push(json!({"link_id":key,"source":r.get::<_,String>(1)?,"src_kind":r.get::<_,String>(2)?,"src_id":r.get::<_,String>(3)?,
          "dst_kind":r.get::<_,String>(4)?,"dst_id":r.get::<_,String>(5)?,"relation":r.get::<_,String>(6)?,"note":r.get::<_,String>(7)?}));
    }
    if !cursor.is_empty() {
        return Err(Invalid("无效游标"));
    }
    let next = if more {
        items[n - 1]["link_id"].clone()
    } else {
        Value::Null
    };
    Ok(json!({"items":items,"has_more":more,"next_cursor":next}))
}
