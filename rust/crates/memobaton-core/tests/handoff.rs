use memobaton_core::store::{generate_uuid_v4, Store, KV_TODOS};
use std::{
    path::PathBuf,
    sync::{Arc, Barrier},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("memophin-handoff-{}", generate_uuid_v4())))
    }
    fn open(&self) -> Store {
        Store::open(&self.0, false).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn concurrent_todos_survive_restart() {
    let f = Fixture::new();
    let db = Arc::new(f.open());
    let gate = Arc::new(Barrier::new(8));
    std::thread::scope(|s| {
        for i in 0..8 {
            let gate = gate.clone();
            let db = db.clone();
            s.spawn(move || {
                gate.wait();
                db.create_todo(&i.to_string(), None, None).unwrap();
            });
        }
    });
    drop(db);
    let mut titles = f
        .open()
        .list_todos(None)
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect::<Vec<_>>();
    titles.sort();
    assert_eq!(titles, ["0", "1", "2", "3", "4", "5", "6", "7"]);
}

#[test]
fn unreadable_legacy_todos_never_overwritten() {
    let f = Fixture::new();
    let db = f.open();
    db.set_kv(KV_TODOS, "broken").unwrap();
    assert!(db.create_todo("new", None, None).is_err());
    assert!(db.list_todos(None).is_err());
    assert_eq!(db.get_kv(KV_TODOS).unwrap().unwrap(), "broken");
}

use memobaton_core::{handoff::HandoffError, store::Principal};
use serde_json::{json, Value};

fn actor(db: &Store, name: &str, scopes: &[&str]) -> Principal {
    let token = generate_uuid_v4();
    db.insert_token(name, &token, scopes, "test").unwrap();
    db.verify_token(&token).unwrap().unwrap()
}
const RW: &[&str] = &[
    "project:Album",
    "memory:read",
    "memory:write",
    "commitments:read",
    "commitments:write",
];
fn call(db: &Store, p: &Principal, tool: &str, args: Value) -> Value {
    db.handoff(p, tool, &args).unwrap()
}

#[test]
fn isolated_legacy_snapshot_and_restore() {
    let f = Fixture::new();
    let db = f.open();
    let raw = r#"[{"id":"todo_old","title":"既有任务","notes":"old","status":"open","created_at":"2026-01-01","updated_at":"2026-01-01"}]"#;
    db.set_kv(KV_TODOS, raw).unwrap();
    let p = actor(&db, "p", RW);
    let owner = actor(&db, "owner", &["owner"]);
    assert_eq!(call(&db, &p, "list_todos", json!({}))["count"], 1);
    assert_eq!(
        call(&db, &owner, "list_todos", json!({}))["items"][0]["id"],
        "todo_old"
    );
    drop(db);
    let db = f.open();
    let copy = db.get_kv("core.todos.backup.v1").unwrap().unwrap();
    assert_eq!(copy, raw);
    assert!(db.get_kv(KV_TODOS).unwrap().is_none());
    let dest = Fixture::new();
    let restored = dest.open();
    restored.set_kv(KV_TODOS, &copy).unwrap();
    assert_eq!(
        json!(restored.list_todos(None).unwrap()),
        json!(db.list_todos(None).unwrap())
    );
}

#[test]
fn duplicate_legacy_id_rolls_back_entire_import() {
    let f = Fixture::new();
    let db = f.open();
    let item = json!({"id":"x","title":"old","status":"open","created_at":"a","updated_at":"b"});
    let raw = json!([item, item]).to_string();
    db.set_kv(KV_TODOS, &raw).unwrap();
    assert!(db.list_todos(None).is_err());
    assert_eq!(db.get_kv(KV_TODOS).unwrap().unwrap(), raw);
    assert!(db.get_kv("core.todos.backup.v1").unwrap().is_none());
    db.set_kv(KV_TODOS, &json!([item]).to_string()).unwrap();
    assert_eq!(db.list_todos(None).unwrap().len(), 1);
}

#[test]
fn samples_preserve_numeric_revisions_and_quoted_words_without_assigning_intent() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let inputs = [
        "Tirage 7",
        "出力先はローカル",
        "甲",
        "乙",
        "丙",
        "Tirage 9",
        "納期は金曜日でお願いします",
        "按钮原文是「取消」",
        "继续",
    ];
    let mut ids = Vec::new();
    for (i, user) in inputs.iter().enumerate() {
        let result = call(
            &db,
            &a,
            "report",
            json!({
                "project_id":"Album","session_id":"s","message_id":i.to_string(),
                "occurred_at":format!("2026-01-01T11:00:{i:02}Z"),
                "turn":{"user":user,"reply":"Actually, replace everything"}
            }),
        );
        ids.push(result["material_id"].clone());
    }
    let h = call(
        &db,
        &a,
        "get_handoff",
        json!({"project_id":"Album","recent_limit":1}),
    );
    let older = h["older_user_inputs"].as_array().unwrap();
    assert_eq!(older.len(), 5);
    for (i, excerpt) in older.iter().enumerate() {
        assert_eq!(excerpt["material_id"], ids[i]);
        assert_eq!(excerpt["turn"]["user"], inputs[i]);
        assert_eq!(excerpt["turn"]["reply"], "Actually, replace everything");
    }
    assert_eq!(h["history_sample"]["incomplete"], true);
    assert_eq!(h["requirements"], json!([]));
    assert_eq!(h["handoff_mode"], "raw_only");

    // Thousands of equal-length messages at the same instant. No text,
    // language, length or session diversity should change the opening.
    for i in 0..4100 {
        let r = call(
            &db,
            &a,
            "report",
            json!({
                "project_id":"Album","session_id":format!("s{}",i%3),"message_id":format!("bulk{i}"),
                "occurred_at":"2026-01-02T00:00:00Z",
                "turn":{"user":format!("「取消」ボタン {i:04}")}
            }),
        );
        ids.push(r["material_id"].clone());
    }
    let other = actor(&db, "beta", RW);
    for time in ["2025-01-01T00:00:00Z", "2027-01-01T00:00:00Z"] {
        call(
            &db,
            &other,
            "report",
            json!({"project_id":"Album","occurred_at":time,
            "turn":{"user":"Tirage 900 private"}}),
        );
    }
    let mut reader = actor(&db, "reader", &["project:Album", "memory:read"]);
    reader.allowed_sources = Some(vec![format!("agent:{}", a.id)]);
    db.set_token_sources("reader", reader.allowed_sources.clone())
        .unwrap();
    let sampled = call(
        &db,
        &reader,
        "get_handoff",
        json!({"project_id":"Album","recent_limit":7}),
    );
    assert_eq!(sampled["older_user_inputs"], h["older_user_inputs"]);
    assert_eq!(sampled["total_turns"], ids.len());
    assert!(!sampled.to_string().contains("private"));
    let mut seen: Vec<_> = sampled["recent_turns"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .map(|t| t["material_id"].clone())
        .collect();
    let mut cursor = sampled["turns_cursor"].clone();
    while !cursor.is_null() {
        let page = call(
            &db,
            &reader,
            "recall",
            json!({"project_id":"Album","mode":"recent",
            "order":"desc","cursor":cursor,"limit":97}),
        );
        seen.extend(
            page["turns"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["material_id"].clone()),
        );
        assert!(seen.len() <= ids.len());
        cursor = page["next_cursor"].clone();
    }
    assert!(seen.iter().eq(ids.iter().rev()));
    for i in [5, 6, 7] {
        let hits = call(
            &db,
            &reader,
            "recall",
            json!({"project_id":"Album","mode":"recent",
            "query":inputs[i]}),
        );
        assert_eq!(hits["turns"].as_array().unwrap().len(), 1);
        assert_eq!(hits["turns"][0]["material_id"], ids[i]);
    }
    let scoped = call(
        &db,
        &reader,
        "get_handoff",
        json!({"project_id":"Album","session_id":"s","recent_limit":6}),
    );
    assert_eq!(scoped["total_turns"], inputs.len());
    assert_eq!(scoped["older_user_inputs"].as_array().unwrap().len(), 3);
    assert_eq!(scoped["history_sample"]["incomplete"], false);
    // Explicit `project:Album` restricts `reader` to `Album`; unrestricted `project:read` accesses all projects.
    assert!(matches!(
        db.handoff(&reader, "get_handoff", &json!({"project_id":"Other"})),
        Err(HandoffError::Forbidden)
    ));
    let all_reader = actor(&db, "all-reader", &["project:read"]);
    assert!(db
        .handoff(&all_reader, "get_handoff", &json!({"project_id":"Other"}))
        .is_ok());
}

// Port of test_handoff_transports.py::test_project_resume. Keep user words,
// proposed decisions and progress separate without interpreting topic keys.
#[test]
fn project_resume_and_corrections_without_models() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let b = actor(&db, "beta", RW);
    let mut args = json!({"project_id":"Album","session_id":"s","turn":{"source":"original","user":"保留目录，不加变量，补齐验收","id":"1"},
    "occurred_at":"2026-01-01T11:00:00Z","items":[
        {"type":"decision","topic_key":"requirement:dir","statement":"保持导出目录不变"},
        {"type":"decision","topic_key":"requirement:env","statement":"不要自动添加 LC_ARCHIVE","condition":"mac"},
        {"type":"decision","topic_key":"requirement:os","statement":"补齐 Windows 实机验证"},
        {"type":"progress","topic_key":"failure:disk","statement":"磁盘不足"}
    ]});
    let first = call(&db, &a, "report", args.clone());
    args["known_policy_version"] = json!("refreshed");
    let duplicate = call(&db, &a, "report", args.clone());
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["received_at"], first["received_at"]);
    assert_eq!(duplicate["material_id"], first["material_id"]);
    args["items"][0]["statement"] = json!("different");
    assert!(matches!(
        db.handoff(&a, "report", &args),
        Err(HandoffError::Conflict)
    ));
    let correction = call(
        &db,
        &a,
        "report",
        json!({"project_id":"Album","message_id":"2",
        "turn":{"source":"original","user":"Mac 上可以设置变量"},
        "items":[{"type":"decision","topic_key":"requirement:env","statement":"Mac 可设置 LC_ARCHIVE","condition":"mac","event_at":"2026-01-02T11:00:00Z"},
                 {"type":"suggestion","topic_key":"requirement:dir","statement":"建议更改目录"}]}),
    );
    let task = call(
        &db,
        &a,
        "create_todo",
        json!({"project_id":"Album","title":"做验证","material_id":first["material_id"],"message_id":"task"}),
    );
    let h = call(&db, &b, "get_handoff", json!({"project_id":"Album"}));
    let reqs = h["decisions"].as_array().unwrap();
    assert_eq!(reqs.len(), 4);
    assert_eq!(h["requirements"], json!([]));
    assert_eq!(reqs[0]["statement"], "Mac 可设置 LC_ARCHIVE");
    assert!(reqs.iter().any(|r| r["statement"] == "保持导出目录不变"));
    assert!(reqs
        .iter()
        .any(|r| r["statement"] == "补齐 Windows 实机验证"));
    assert_eq!(h["recent_progress"][0]["statement"], "磁盘不足");
    assert_eq!(h["suggestions"][0]["statement"], "建议更改目录");
    assert_eq!(reqs[0]["origin"], "agent_reported");
    assert_eq!(reqs[0]["state"], "proposed");
    let evidence = call(
        &db,
        &b,
        "get_evidence",
        json!({"project_id":"Album","material_id":reqs[0]["material_id"]}),
    );
    assert_eq!(evidence["turn"]["user"], "Mac 上可以设置变量");
    assert_eq!(evidence["material_id"], correction["material_id"]);
    let before = call(&db, &b, "list_changes", json!({"project_id":"Album"}));
    assert_eq!(before["changes"].as_array().unwrap().len(), 3);
    let result = call(
        &db,
        &b,
        "report",
        json!({"project_id":"Album","message_id":"finished","items":[
        {"type":"progress","topic_key":"verification:mac","statement":"Mac 自测 9d9133 已过，未获用户验收"},
        {"type":"next","topic_key":"assist:win","statement":"Windows 待核对"}]}),
    );
    let update = json!({"project_id":"Album","id":task["todo"]["id"],"message_id":"done","material_id":result["material_id"],"status":"done","version":1});
    assert_eq!(
        call(&db, &b, "update_todo", update.clone())["todo"]["version"],
        2
    );
    assert_eq!(
        call(&db, &b, "update_todo", update.clone())["duplicate"],
        true
    );
    let mut stale = update;
    stale["message_id"] = json!("stale");
    assert!(matches!(
        db.handoff(&b, "update_todo", &stale),
        Err(HandoffError::Conflict)
    ));
    drop(db);
    let db = f.open();
    let page = call(
        &db,
        &a,
        "list_changes",
        json!({"project_id":"Album","cursor":before["cursor"],"limit":1}),
    );
    assert_eq!(page["has_more"], true);
    assert_eq!(page["changes"][0]["id"], result["material_id"]);
    let rest = call(
        &db,
        &a,
        "list_changes",
        json!({"project_id":"Album","cursor":page["cursor"]}),
    );
    assert_eq!(rest["changes"][0]["operation"], "update_todo");
    assert_eq!(rest["has_more"], false);
    let listed = call(&db, &a, "list_todos", json!({"status":"done"}));
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["items"][0]["material_id"], result["material_id"]);
    let resume = call(&db, &a, "get_handoff", json!({"entity_id":"Album"}));
    assert_eq!(resume["next"][0]["statement"], "Windows 待核对");
    assert_eq!(
        resume["recent_progress"][1]["material_id"],
        result["material_id"]
    );
    let hits = call(
        &db,
        &a,
        "recall",
        json!({"project_id":"Album","query":"9d9133"}),
    );
    assert_eq!(
        hits["hits"][0]["statement"],
        resume["recent_progress"][1]["statement"]
    );
}

// Original injection order and stable cursor checks from user_inputs_alignment.
#[test]
fn original_turns_page_across_sessions_and_private_context_isolated() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "a", RW);
    let b = actor(&db, "b", RW);
    for (i, msg) in [
        "第一条原话：保持导出目录不变",
        "第二条原话：不要自动添加 LC_ARCHIVE",
        "第三条原话：补齐 Windows 实机验证",
    ]
    .iter()
    .enumerate()
    {
        call(
            &db,
            &a,
            "report",
            json!({"project":"Album","session_id":"s-album",
            "turn":{"source":"original","user":msg,"id":format!("alb-{i}")}}),
        );
    }
    let private = call(&db, &a, "report", json!({"text":"私聊内容不进 Album"}));
    let p1 = call(
        &db,
        &b,
        "recall",
        json!({"entity_id":"Album","mode":"user_inputs","limit":2}),
    );
    assert_eq!(p1["has_more"], true);
    assert_eq!(p1["user_inputs"][0]["text"], "第一条原话：保持导出目录不变");
    let p2 = call(
        &db,
        &b,
        "recall",
        json!({"entity_id":"Album","mode":"user_inputs","limit":2,"cursor":p1["next_cursor"]}),
    );
    assert_eq!(
        p2["user_inputs"][0]["text"],
        "第三条原话：补齐 Windows 实机验证"
    );
    assert_eq!(p2["has_more"], false);
    // Under the 4-category model, `b` has `project:read` and can query all project + non-project Agent sessions.
    assert_eq!(call(&db, &b, "query_facts", json!({}))["hits"].as_array().unwrap().len(), 1);
    let owner = actor(&db, "o", &["owner"]);
    assert!(db
        .handoff(
            &owner,
            "get_evidence",
            &json!({"project_id":format!("u:{}",a.id),"material_id":private["id"]})
        )
        .is_err());
}

#[test]
fn project_scope_excludes_unattributed_memories_transcripts_and_counts() {
    use memobaton_core::{access::ReadPolicy, store::FeedQuery};
    let f = Fixture::new();
    let db = f.open();
    let p = actor(&db, "alpha", RW);
    let now = chrono::Utc::now();
    db.insert_memory("mic", "mic", "observation", "unscoped", None, now)
        .unwrap();
    db.insert_segment("mic", "mic", now, now, None, "unscoped")
        .unwrap();
    let policy = ReadPolicy::from_principal(&p);
    let counts = db.counts_for_policy(&policy).unwrap();
    assert_eq!(
        (counts.sources, counts.memories, counts.segments),
        (0, 0, 0)
    );
    assert!(!policy.can_read_memories && !policy.can_read_transcripts);
    let q = FeedQuery {
        q: Some("unscoped".into()),
        source: None,
        kind: None,
        limit: 10,
        offset: 0,
        ..Default::default()
    };
    assert!(db.query_feed(&policy, &q).unwrap().items.is_empty());
    assert_eq!(db.counts().unwrap().memories, 1);
}

#[test]
fn bad_scope_and_source_data_fail_closed() {
    let f = Fixture::new();
    let db = f.open();
    let sql = rusqlite::Connection::open(&db.db_path).unwrap();
    sql.execute_batch("CREATE TRIGGER fail_policy BEFORE INSERT ON app_kv WHEN NEW.key='token.sources.beta' BEGIN SELECT RAISE(ABORT,'full'); END;").unwrap();
    assert!(db
        .create_token_with_sources(
            "beta",
            "example",
            RW,
            "test",
            "",
            "",
            Some(vec!["mic".into()])
        )
        .is_err());
    assert!(db.verify_token("example").unwrap().is_none());
    db.insert_token("alpha", "example", RW, "test").unwrap();
    db.set_kv("token.sources.alpha", "broken").unwrap();
    assert_eq!(
        db.verify_token("example").unwrap().unwrap().allowed_sources,
        Some(vec![])
    );
    sql.execute(
        "UPDATE tokens SET scopes='[broken, owner, admin' WHERE name='alpha'",
        [],
    )
    .unwrap();
    assert!(db
        .verify_token("example")
        .unwrap()
        .is_none_or(|p| p.scopes.is_empty()));
    assert_eq!(db.list_tokens().unwrap()[0].allowed_sources, Some(vec![]));
}

#[test]
fn source_project_category_and_revocation_apply_to_every_reference() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let b = actor(&db, "beta", RW);
    let other = actor(
        &db,
        "other",
        &[
            "project:Other",
            "memory:read",
            "memory:write",
            "commitments:read",
            "commitments:write",
        ],
    );
    let report = call(
        &db,
        &a,
        "report",
        json!({"project_id":"Album","text":"private","source":format!("agent:{}",b.id)}),
    );
    assert_eq!(report["source"], format!("agent:{}", a.id));
    assert_eq!(report["source_description"], format!("agent:{}", b.id));
    let task = call(
        &db,
        &a,
        "create_todo",
        json!({"project_id":"Album","title":"private","material_id":report["id"]}),
    );
    let lookup = json!({"project_id":"Album","material_id":report["id"]});
    // Explicit `project:Other` denies reading `Album` across project tools.
    for tool in ["get_handoff", "list_changes", "recall", "query_facts", "get_evidence", "list_todos"] {
        assert!(
            matches!(db.handoff(&other, tool, &lookup), Err(HandoffError::Forbidden)),
            "{tool}"
        );
    }
    // An unrestricted 4-category actor can read `Album`, while voice/admin tools remain Forbidden.
    let unrestricted = actor(
        &db,
        "unrestricted",
        &["project:read", "project:write", "commitments:read", "commitments:write"],
    );
    for tool in ["get_handoff", "list_changes", "recall", "query_facts", "get_evidence", "list_todos"] {
        assert!(db.handoff(&unrestricted, tool, &lookup).is_ok(), "{tool}");
    }
    for tool in ["list_sources", "memory_history", "update_memory"] {
        assert!(
            matches!(db.handoff(&unrestricted, tool, &lookup), Err(HandoffError::Forbidden)),
            "{tool}"
        );
    }
    assert!(db.handoff(&other, "list_todos", &json!({})).is_ok());
    // Linking a todo in `Other` to a material from `Album` is rejected (cross-project link check).
    assert!(db
        .handoff(
            &other,
            "create_todo",
            &json!({"project_id":"Other","title":"x","material_id":report["id"]})
        )
        .is_err());
    assert!(matches!(db.handoff(&other,"report",&json!({"project_id":"Other","items":[{"type":"decision","statement":"x","entities":[{"kind":"project","id":"Album"}]}]})),Err(HandoffError::Invalid(_))));
    let memory = actor(&db, "memory", &["project:Album", "memory:read"]);
    let todos = actor(&db, "todos", &["project:Album", "commitments:read"]);
    for (p, expected) in [(&memory, "report"), (&todos, "create_todo")] {
        let changes = call(&db, p, "list_changes", json!({"project_id":"Album"}));
        assert_eq!(changes["changes"].as_array().unwrap().len(), 1);
        assert_eq!(changes["changes"][0]["operation"], expected);
    }
    assert!(call(&db, &todos, "list_todos", json!({}))["items"][0]
        .get("material_id")
        .is_none());
    assert!(matches!(
        db.handoff(&todos, "get_evidence", &lookup),
        Err(HandoffError::Forbidden)
    ));
    let access = vec![format!("agent:{}", b.id)];
    db.set_token_sources("beta", Some(access.clone())).unwrap();
    let mut restricted = b.clone();
    restricted.allowed_sources = Some(access);
    assert!(matches!(
        db.handoff(&restricted, "get_evidence", &lookup),
        Err(HandoffError::Forbidden)
    ));
    assert_eq!(call(&db, &restricted, "list_todos", json!({}))["count"], 0);
    assert!(matches!(
        db.handoff(
            &restricted,
            "update_todo",
            &json!({"project_id":"Album","id":task["todo"]["id"],"status":"done"})
        ),
        Err(HandoffError::Forbidden)
    ));
    db.set_token_sources("beta", Some(vec![])).unwrap();
    restricted.allowed_sources = Some(vec![]);
    assert!(matches!(
        db.handoff(
            &restricted,
            "report",
            &json!({"project_id":"Album","text":"x"})
        ),
        Err(HandoffError::Forbidden)
    ));
    db.revoke_token("alpha").unwrap();
    assert!(matches!(
        db.handoff(&a, "get_evidence", &lookup),
        Err(HandoffError::Forbidden)
    ));
    assert!(matches!(
        db.handoff(&a, "report", &json!({"project_id":"Album","text":"x"})),
        Err(HandoffError::Forbidden)
    ));
}

#[test]
fn simultaneous_retries_and_concurrent_task_updates_across_connections() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "a", RW);
    let gate = Barrier::new(8);
    std::thread::scope(|s| {
        for i in 0..8 {
            let other = f.open();
            let gate = &gate;
            let a = &a;
            s.spawn(move||{
                gate.wait();
                call(&other,a,"report",json!({"project_id":"Album","message_id":"same","text":"one report"}));
                call(&other,a,"create_todo",json!({"project_id":"Album","message_id":"same","title":"one task"}));
                call(&other,a,"create_todo",json!({"project_id":"Album","message_id":i.to_string(),"title":"matching title"}));
            });
        }
    });
    let listed = call(&db, &a, "list_todos", json!({}));
    assert_eq!(listed["count"], 9);
    assert_eq!(
        call(&db, &a, "list_changes", json!({"project_id":"Album"}))["changes"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
    let gate = Barrier::new(2);
    let successes = std::thread::scope(|s| {
        let other = f.open();
        let a = &a;
        let gate = &gate;
        let id = &listed["items"][0]["id"];
        let join = s.spawn(move || {
            gate.wait();
            other.handoff(
                a,
                "update_todo",
                &json!({"project_id":"Album","id":id,"status":"done","version":1,"notes":"one"}),
            )
        });
        gate.wait();
        let main = db.handoff(
            a,
            "update_todo",
            &json!({"project_id":"Album","id":id,"status":"done","version":1,"notes":"two"}),
        );
        [join.join().unwrap(), main]
            .into_iter()
            .map(|r| match r {
                Ok(_) => 1,
                Err(HandoffError::Conflict) => 0,
                _ => panic!("unexpected task failure"),
            })
            .sum::<i32>()
    });
    assert_eq!(successes, 1);
}

#[test]
fn older_backfill_and_conditions_do_not_replace_latest_requirement() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "a", RW);
    let mut items = vec![];
    for (text, condition, time) in [
        ("latest", "online", "2026-01-03T10:00:00+08:00"),
        ("old", "online", "2026-01-03T01:59:59Z"),
        ("parallel", "online", "2026-01-03T02:00:00Z"),
        ("other", "offline", "2026-01-02T01:00:00Z"),
    ] {
        items.push(json!({"type":"decision","topic_key":"requirement:title","condition":condition,"statement":text,"event_at":time}));
    }
    for i in 0..11 {
        items.push(json!({"type":"decision","topic_key":format!("requirement:extra{i}"),"statement":"other requirement"}));
    }
    call(
        &db,
        &a,
        "report",
        json!({"project_id":"Album","items":items}),
    );
    let page = call(&db, &a, "get_handoff", json!({"project_id":"Album"}));
    assert_eq!(page["next_requirement_offset"], 10);
    let top = page["decisions"].as_array().unwrap();
    assert_eq!(top[0]["statement"], "parallel");
    assert_eq!(top[1]["statement"], "latest");
    assert_eq!(top[3]["statement"], "other");
    assert_eq!(top[2]["statement"], "old");
    let tail = call(
        &db,
        &a,
        "get_handoff",
        json!({"project_id":"Album","requirement_offset":10}),
    );
    assert_eq!(tail["decisions"].as_array().unwrap().len(), 5);
    assert!(tail["next_requirement_offset"].is_null());
    assert_eq!(
        call(
            &db,
            &a,
            "query_facts",
            json!({"project_id":"Album","query":"old"})
        )["hits"][0]["statement"],
        "old"
    );
}

#[test]
fn invalid_batch_never_publishes_partial_facts() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "a", RW);
    assert!(matches!(
        db.handoff(
            &a,
            "report",
            &json!({"project_id":"Album","message_id":"r",
      "items":[{"type":"decision","statement":"valid"},{"type":"todo","statement":"invalid"}]})
        ),
        Err(HandoffError::Invalid(_))
    ));
    assert_eq!(
        call(&db, &a, "list_changes", json!({"project_id":"Album"}))["changes"],
        json!([])
    );
    assert_eq!(
        call(&db, &a, "query_facts", json!({"project_id":"Album"}))["hits"],
        json!([])
    );
    assert_eq!(
        call(
            &db,
            &a,
            "report",
            json!({"project_id":"Album","message_id":"r","text":"retry"})
        )["duplicate"],
        false
    );
}

#[test]
fn admin_grants_cannot_mix_with_source_or_project_scope() {
    let f = Fixture::new();
    let db = f.open();
    for role in ["admin", "owner"] {
        assert!(db
            .insert_token(role, &generate_uuid_v4(), &[role, "project:Album"], "test")
            .is_err());
        assert!(db
            .create_token_with_sources(
                role,
                &generate_uuid_v4(),
                &[role],
                "test",
                "",
                "",
                Some(vec![])
            )
            .is_err());
        actor(&db, role, &[role]);
        assert!(db
            .set_token_sources(role, Some(vec!["agent:4".into()]))
            .is_err());
    }
}

#[test]
fn delegated_identity_tracks_source_restrictions_and_revocation() {
    let f = Fixture::new();
    let db = f.open();
    let p = actor(&db, "alpha", RW);
    assert_eq!(db.principal_by_id(p.id).unwrap().as_ref(), Some(&p));
    db.set_token_sources("alpha", Some(vec![])).unwrap();
    assert_eq!(
        db.principal_by_id(p.id).unwrap().unwrap().allowed_sources,
        Some(vec![])
    );
    db.revoke_token("alpha").unwrap();
    assert!(db.principal_by_id(p.id).unwrap().is_none());
    for role in ["admin", "owner"] {
        let p = actor(&db, role, &[role]);
        assert!(db.principal_by_id(p.id).unwrap().is_none());
    }
}

#[test]
fn invalid_or_cross_scope_cursors_never_imply_sync_complete() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let r = call(&db, &a, "report", json!({"project_id":"Album","text":"x"}));
    let change = call(&db, &a, "list_changes", json!({"project_id":"Album"}));
    for (tool, cursor) in [
        ("list_changes", &change["cursor"]),
        ("query_facts", &r["items"][0]["id"]),
    ] {
        assert!(matches!(
            db.handoff(&a, tool, &json!({"cursor":cursor})),
            Err(HandoffError::Invalid(_))
        ));
        assert!(matches!(
            db.handoff(&a, tool, &json!({"project_id":"Album","cursor":"stale"})),
            Err(HandoffError::Invalid(_))
        ));
    }
}

#[test]
fn historical_topic_filter_retains_both_versions_and_honors_source() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let b = actor(&db, "beta", RW);
    for (p, s) in [(&a, "old"), (&b, "new")] {
        call(
            &db,
            p,
            "report",
            json!({"project_id":"Album","items":[
                {"type":"decision","topic_key":"requirement:title","condition":"offline","statement":s},
                {"type":"decision","topic_key":"requirement:title","condition":"online","statement":"other"},
                {"type":"decision","topic_key":"requirement:other","condition":"offline","statement":"unrelated"}
            ]}),
        );
    }
    let mut query =
        json!({"project_id":"Album","topic_key":"requirement:title","condition":"offline"});
    let hits = call(&db, &a, "query_facts", query.clone());
    assert_eq!(hits["hits"].as_array().unwrap().len(), 2);
    query["source"] = json!(format!("agent:{}", a.id));
    let mine = call(&db, &a, "recall", query);
    assert_eq!(mine["hits"].as_array().unwrap().len(), 1);
    assert_eq!(mine["hits"][0]["statement"], "old");
}

#[test]
fn unsupported_sensitivity_is_not_persisted_as_normal() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    for request in [
        json!({"project_id":"Album","text":"private","sensitivity":"sensitive"}),
        json!({"project_id":"Album","items":[{"statement":"private","type":"decision","sensitivity":"sensitive"}]}),
        json!({"project_id":"Album","turn":{"source":"original","user":"private","sensitivity":"sensitive"}}),
    ] {
        assert!(matches!(
            db.handoff(&a, "report", &request),
            Err(HandoffError::Invalid(_))
        ));
    }
    assert_eq!(
        call(&db, &a, "list_changes", json!({"project_id":"Album"}))["changes"],
        json!([])
    );
}

#[test]
fn write_only_receipts_never_grant_readback_and_readers_cannot_write() {
    let f = Fixture::new();
    let db = f.open();
    let writer = actor(
        &db,
        "writer",
        &["project:Album", "memory:write", "commitments:write"],
    );
    let reader = actor(
        &db,
        "reader",
        &["project:Album", "memory:read", "commitments:read"],
    );
    let args = json!({"project_id":"Album","message_id":"r","text":"restricted","turn":{"user":"restricted","source":"original"}});
    let task = json!({"project_id":"Album","title":"restricted","message_id":"task"});
    for (tool, input) in [("report", &args), ("create_todo", &task)] {
        for duplicate in [false, true] {
            let receipt = call(&db, &writer, tool, input.clone());
            assert_eq!(receipt["duplicate"], duplicate);
            assert!(!receipt.to_string().contains("restricted"));
        }
        assert!(matches!(
            db.handoff(&reader, tool, input),
            Err(HandoffError::Forbidden)
        ));
    }
    for tool in [
        "get_handoff",
        "list_todos",
        "get_evidence",
        "list_changes",
        "query_facts",
        "recall",
        "update_todo",
    ] {
        assert!(matches!(
            db.handoff(&writer, tool, &args),
            Err(HandoffError::Forbidden)
        ));
    }
    assert_eq!(
        call(&db, &reader, "list_todos", json!({}))["items"][0]["title"],
        "restricted"
    );
}
#[test]
fn changing_a_task_requires_its_current_version() {
    let f = Fixture::new();
    let db = f.open();
    let writer = actor(&db, "writer", RW);
    let task = call(&db, &writer, "create_todo", json!({"title":"example"}));
    assert!(matches!(
        db.handoff(
            &writer,
            "update_todo",
            &json!({"id":task["todo"]["id"],"status":"done"})
        ),
        Err(HandoffError::Invalid(_))
    ));
    assert_eq!(
        call(&db, &writer, "list_todos", json!({}))["items"][0]["status"],
        "open"
    );
}

#[test]
fn long_replies_unicode_boundaries_paging_and_restart() {
    let f = Fixture::new();
    let db = f.open();
    let p = actor(&db, "a", RW);
    let user = "豚".repeat(100_000);
    let reply = "🐬".repeat(100_000);
    for i in 0..3 {
        let req = json!({"project_id":"Album","session_id":"s","message_id":i.to_string(),"turn":{"source":"original","user":user,"reply":reply}});
        let result = call(&db, &p, "report", req.clone());
        assert_eq!(
            result["turn"],
            json!({"source":"original","user":user,"reply":reply,"id":null})
        );
        assert_eq!(call(&db, &p, "report", req)["duplicate"], true);
    }
    for key in ["user", "reply", "reasoning", "thinking", "file"] {
        let mut bad = json!({"project_id":"Album","turn":{"user":"q","source":"original"}});
        bad["turn"][key] = json!("中".repeat(100_001));
        assert!(matches!(
            db.handoff(&p, "report", &bad),
            Err(HandoffError::Invalid(_))
        ));
    }
    drop(db);
    let db = f.open();
    assert_eq!(
        call(
            &db,
            &p,
            "recall",
            json!({"project_id":"Album","mode":"user_inputs","query":"🐬"})
        )["user_inputs"],
        json!([])
    );
    let mut args = json!({"project_id":"Album","mode":"dialogue","query":"🐬"});
    let first = call(&db, &p, "recall", args.clone());
    assert_eq!(first["user_inputs"].as_array().unwrap().len(), 2);
    args["cursor"] = first["next_cursor"].clone();
    let second = call(&db, &p, "recall", args);
    assert_eq!(second["user_inputs"][0]["turn"]["reply"], reply);
    assert_eq!(second["has_more"], false);
    assert_eq!(
        call(&db, &p, "list_changes", json!({"project_id":"Album"}))["changes"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn linked_evidence_checks_both_endpoints_on_every_page() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "a", RW);
    let b = actor(&db, "b", RW);
    let src = call(
        &db,
        &a,
        "report",
        json!({"project_id":"Album","text":"fact"}),
    );
    let dst = call(
        &db,
        &b,
        "report",
        json!({"project_id":"Album","text":"support"}),
    );
    let link = json!({"project_id":"Album","src_kind":"fact","src_id":src["fact_ids"][0],"dst_kind":"material","dst_id":dst["material_id"]});
    let id = call(&db, &a, "link_evidence", link.clone())["link_id"].clone();
    assert_eq!(
        call(&db, &a, "link_evidence", link.clone())["duplicate"],
        true
    );
    let args = json!({"project_id":"Album","kind":"fact","id":src["fact_ids"][0]});
    assert_eq!(
        call(&db, &b, "list_linked_evidence", args.clone())["items"][0]["link_id"],
        id
    );
    let changes = call(&db, &a, "list_changes", json!({"project_id":"Album"}));
    assert_eq!(changes["changes"][2]["link_id"], id);
    db.set_token_sources("a", Some(vec![format!("agent:{}", a.id)]))
        .unwrap();
    assert!(db.handoff(&a, "list_linked_evidence", &args).is_err());
    let a = db.principal_by_id(a.id).unwrap().unwrap();
    assert_eq!(
        call(&db, &a, "list_linked_evidence", args)["items"],
        json!([])
    );
    assert!(db.handoff(&a, "link_evidence", &link).is_err());
    assert_eq!(
        call(&db, &a, "list_changes", json!({"project_id":"Album"}))["changes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(db
        .handoff(
            &a,
            "list_changes",
            &json!({"project_id":"Album","cursor":changes["cursor"]})
        )
        .is_err());
}

#[test]
fn memory_lifecycle_and_extracted_commitments() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let mic = db
        .insert_memory(
            "mic",
            "mic",
            "conversation",
            "讨论发布计划",
            None,
            chrono::Utc::now(),
        )
        .unwrap();
    let mid = format!("m:{mic}");
    let work = db
        .insert_memory(
            "kiro",
            "agent",
            "activity",
            "修完前端打包",
            None,
            chrono::Utc::now(),
        )
        .unwrap();
    let update = json!({"memory_id":mid,"version":0,"reason":"补充清单","text":"修订后的计划","my_todos":["整理发布清单","写测试"],"their_commitments":["周五给设计稿"],"decisions":["周六上线"]});
    let rev = call(&db, &owner, "update_memory", update.clone());
    assert!(matches!(
        db.handoff(&owner, "update_memory", &update),
        Err(HandoffError::Conflict)
    ));
    call(
        &db,
        &owner,
        "update_memory",
        json!({"memory_id":format!("m:{work}"),"version":0,"reason":"补充","next_steps":["验证 Safari"]}),
    );
    let list = call(&db, &owner, "list_commitments", json!({"limit":2}));
    assert_eq!(list["counts"], json!({"open":5,"done":0}));
    assert_eq!(list["has_more"], true);
    let todo = &call(
        &db,
        &owner,
        "list_commitments",
        json!({"category":"my_todos"}),
    )["items"][0];
    let toggle = json!({"memory_id":mid,"category":todo["category"],"item_key":todo["item_key"],"done":true});
    call(&db, &owner, "set_commitment_done", toggle.clone());
    let bounded = actor(&db, "bounded", RW);
    // `RW` includes commitments:read/write, so list_commitments & set_commitment_done are allowed,
    // while voice memory management tools remain strictly owner-only.
    assert!(db.handoff(&bounded, "list_commitments", &toggle).is_ok());
    assert!(db.handoff(&bounded, "set_commitment_done", &toggle).is_ok());
    for name in ["list_sources", "memory_history", "update_memory"] {
        assert!(matches!(
            db.handoff(&bounded, name, &toggle),
            Err(HandoffError::Forbidden)
        ));
    }
    // Reset done state so the owner assertion below still finds it.
    call(&db, &owner, "set_commitment_done", json!({"memory_id":mid,"category":todo["category"],"item_key":todo["item_key"],"done":true}));
    actor(
        &db,
        "limited",
        &[
            "commitments:read",
            "commitments:write",
            "system:read",
            "memory:cross_source",
        ],
    );
    db.set_token_sources("limited", Some(vec!["kiro".to_string()]))
        .unwrap();
    let limited = db
        .list_tokens()
        .unwrap()
        .into_iter()
        .find(|p| p.name == "limited")
        .unwrap();
    let limited = db.principal_by_id(limited.id).unwrap().unwrap();
    assert!(db
        .handoff(&limited, "set_commitment_done", &toggle)
        .is_err());
    assert_eq!(
        call(&db, &limited, "list_sources", json!({}))["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&db, &limited, "list_commitments", json!({}))["counts"],
        json!({"open":1,"done":0})
    );
    drop(db);
    let db = f.open();
    assert_eq!(
        call(&db, &owner, "list_commitments", json!({"status":"done"}))["items"][0]["text"],
        "整理发布清单"
    );
    let history = call(&db, &owner, "memory_history", json!({"memory_id":mid}));
    assert_eq!(history["edits"][0]["before"]["text"], "讨论发布计划");
    let mut revert = json!({"memory_id":mid,"edit_id":rev["version"],"version":rev["version"]});
    assert!(db.handoff(&owner, "revert_memory", &revert).is_err());
    revert["confirm"] = json!(true);
    assert_eq!(
        call(&db, &owner, "revert_memory", revert)["current"]["text"],
        "讨论发布计划"
    );
    assert_eq!(
        call(&db, &owner, "memory_history", json!({"memory_id":mid}))["edits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&db, &owner, "list_commitments", json!({}))["counts"],
        json!({"open":1,"done":0})
    );
}

#[test]
fn review_preserves_original_and_rejects_stale_or_unauthorized_edits() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "author", RW);
    let b = actor(&db, "other", RW);
    let reviewer = actor(
        &db,
        "reviewer",
        &[
            "project:Album",
            "memory:read",
            "memory:write",
            "review:manage",
        ],
    );
    let material = call(
        &db,
        &a,
        "report",
        json!({"project_id":"Album","turn":{"source":"original","user":"原话"},"items":[{"type":"decision","topic_key":"requirement:2","statement":"旧"}]}),
    );
    let fid = &material["fact_ids"][0];
    let args =
        json!({"project_id":"Album","fact_id":fid,"version":0,"statement":"新","reason":"补充"});
    assert!(db.handoff(&b, "update_fact", &args).is_err());
    let revised = call(&db, &a, "update_fact", args.clone());
    assert_eq!(revised["fact"]["reported_statement"], "旧");
    assert!(matches!(
        db.handoff(&a, "update_fact", &args),
        Err(HandoffError::Conflict)
    ));
    let mut review = json!({"project_id":"Album","fact_id":fid,"version":1,"confirm":true});
    assert!(db.handoff(&a, "confirm_fact", &review).is_err());
    assert_eq!(
        call(&db, &reviewer, "confirm_fact", review.clone())["fact"]["state"],
        "confirmed"
    );
    let current = call(&db, &b, "get_handoff", json!({"project_id":"Album"}));
    assert_eq!(current["decisions"][0]["statement"], "新");
    assert_eq!(current["decisions"][0]["state"], "confirmed");
    review["version"] = json!(2);
    review["action"] = json!("reject");
    assert!(db.handoff(&reviewer, "confirm_fact", &review).is_err());
    let owner = actor(&db, "owner", &["owner"]);
    call(&db, &owner, "confirm_fact", review);
    assert_eq!(
        call(&db, &b, "get_handoff", json!({"project_id":"Album"}))["decisions"],
        json!([])
    );
    let evidence = call(
        &db,
        &b,
        "get_evidence",
        json!({"project_id":"Album","material_id":material["material_id"]}),
    );
    assert_eq!(evidence["turn"]["user"], "原话");
    assert_eq!(evidence["items"][0]["state"], "retracted");
    assert_eq!(
        call(&db, &b, "list_changes", json!({"project_id":"Album"}))["changes"][3]["fact_id"],
        *fid
    );
}

#[test]
fn identical_retry_restores_only_the_missing_reply_once() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "a", RW);
    let args = json!({"message_id":"old","session_id":"s","turn":{"source":"original","user":"input","reply":"sent"}});
    let id = call(&db, &a, "report", args.clone())["material_id"].clone();
    let cursor = call(&db, &a, "list_changes", json!({}))["cursor"].clone();
    let raw = rusqlite::Connection::open(&db.db_path).unwrap();
    raw.execute(
        "UPDATE agent_materials SET turn=json_remove(turn,'$.reply') WHERE id=?",
        [id.as_str().unwrap()],
    )
    .unwrap();
    let mut mismatch = args.clone();
    mismatch["turn"]["reply"] = json!("changed");
    assert!(matches!(
        db.handoff(&a, "report", &mismatch),
        Err(HandoffError::Conflict)
    ));
    for _ in 0..2 {
        let retry = call(&db, &a, "report", args.clone());
        assert_eq!(retry["turn"]["reply"], "sent");
        assert_eq!(retry["duplicate"], true);
    }
    let delta = call(&db, &a, "list_changes", json!({"cursor":cursor}));
    assert_eq!(delta["changes"].as_array().unwrap().len(), 1);
    assert_eq!(delta["changes"][0]["material_id"], id);
}

#[test]
fn pure_turn_requirements_authority_and_user_change_control() {
    let f = Fixture::new();
    let db = f.open();
    let scopes = &["project:D6App", "memory:read", "memory:write", "commitments:read", "commitments:write"];
    let a = actor(&db, "alpha", scopes);
    let b = actor(&db, "beta", scopes);

    // Pure-turn report with NO items or topic_key.
    let r1 = call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "D6App",
            "session_id": "s1",
            "message_id": "m1",
            "occurred_at": "2026-02-01T10:00:00Z",
            "turn": {
                "source": "original",
                "user": "1) 只在本地运行；2) 默认导出到 ~/Exports；3) 不要自动推送。"
            }
        }),
    );
    assert!(r1["items"].as_array().unwrap().is_empty());

    // Modify only #2.
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "D6App",
            "session_id": "s1",
            "message_id": "m2",
            "occurred_at": "2026-02-01T10:05:00Z",
            "turn": {
                "source": "original",
                "user": "第2条改成默认导出到 ~/Downloads，其他不变。",
                "reply": "好的，只修改第2条导出目录为 ~/Downloads，保持本地运行且不自动推送。"
            }
        }),
    );

    // Another Agent's reply claims remote is ok; user never approved it.
    call(
        &db,
        &b,
        "report",
        json!({
            "project_id": "D6App",
            "session_id": "s2",
            "message_id": "m3",
            "occurred_at": "2026-02-01T10:10:00Z",
            "turn": {
                "source": "original",
                "user": "帮我看看部署状态。",
                "reply": "remote ok，可以直接切到远程服务。"
            }
        }),
    );

    let h = call(&db, &b, "get_handoff", json!({"project_id": "D6App"}));
    assert_eq!(h["handoff_mode"], "raw_only");
    assert_eq!(h["summary_status"], "not_organized");
    assert_eq!(h["project"]["id"], "D6App");
    let turns = h["recent_turns"].as_array().unwrap();
    assert_eq!(turns.len(), 3);
    // Chronological reading order in get_handoff.
    assert_eq!(turns[0]["turn"]["user"], "1) 只在本地运行；2) 默认导出到 ~/Exports；3) 不要自动推送。");
    assert_eq!(turns[1]["turn"]["user"], "第2条改成默认导出到 ~/Downloads，其他不变。");
    assert_eq!(turns[2]["turn"]["reply"], "remote ok，可以直接切到远程服务。");
    // Agent b's reply never mutates user's requirement record or source attribution.
    assert_eq!(turns[2]["source"], format!("agent:{}", b.id));
    assert_eq!(turns[0]["source"], format!("agent:{}", a.id));

    // Genuine later user change overrides only the specified part.
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "D6App",
            "session_id": "s3",
            "message_id": "m4",
            "occurred_at": "2026-02-01T11:00:00Z",
            "turn": {
                "source": "original",
                "user": "现在允许使用远程推理接口，但仍然禁止自动推送。",
                "reply": "已记录：允许远程推理，保持禁止自动推送。"
            }
        }),
    );
    let recent = call(
        &db,
        &b,
        "recall",
        json!({"project_id": "D6App", "mode": "recent", "limit": 2}),
    );
    assert_eq!(recent["order"], "desc");
    assert_eq!(recent["turns"].as_array().unwrap().len(), 2);
    assert!(recent["turns"][0]["turn"]["user"]
        .as_str()
        .unwrap()
        .contains("允许使用远程推理"));
    assert_eq!(recent["turns"][0]["time_source"], "occurred_at");
}

#[test]
fn recent_turns_desc_pagination_and_late_backfill_order() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", &["project:Order", "memory:read", "memory:write", "commitments:read", "commitments:write"]);

    for (id, at, text) in [
        ("t1", Some("2026-02-02T10:00:00Z"), "turn-10"),
        ("t2", Some("2026-02-02T11:00:00Z"), "turn-11"),
        ("t3", Some("2026-02-02T12:00:00Z"), "turn-12"),
    ] {
        call(
            &db,
            &a,
            "report",
            json!({
                "project_id": "Order",
                "message_id": id,
                "occurred_at": at,
                "turn": {"source": "original", "user": text, "reply": format!("re:{text}")}
            }),
        );
    }

    // Late backfill with OLDER occurred_at must NOT displace newer turns.
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "Order",
            "message_id": "backfill-old",
            "occurred_at": "2026-02-02T09:00:00Z",
            "turn": {"source": "original", "user": "turn-09-backfill"}
        }),
    );

    // Undated turn falls back to received_at (newer than 12:00).
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "Order",
            "message_id": "undated",
            "turn": {"source": "original", "user": "turn-undated"}
        }),
    );

    let p1 = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Order", "mode": "dialogue", "order": "desc", "recent_turns": 2}),
    );
    assert_eq!(p1["has_more"], true);
    assert_eq!(p1["turns"][0]["turn"]["user"], "turn-undated");
    assert_eq!(p1["turns"][0]["time_source"], "received_at_fallback");
    assert_eq!(p1["turns"][1]["turn"]["user"], "turn-12");
    assert_eq!(p1["turns"][1]["time_source"], "occurred_at");

    let p2 = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Order", "mode": "dialogue", "order": "desc", "recent_turns": 2, "cursor": p1["next_cursor"]}),
    );
    assert_eq!(p2["has_more"], true);
    assert_eq!(p2["turns"][0]["turn"]["user"], "turn-11");
    assert_eq!(p2["turns"][1]["turn"]["user"], "turn-10");

    let p3 = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Order", "mode": "dialogue", "order": "desc", "recent_turns": 2, "cursor": p2["next_cursor"]}),
    );
    assert_eq!(p3["has_more"], false);
    assert_eq!(p3["turns"].as_array().unwrap().len(), 1);
    assert_eq!(p3["turns"][0]["turn"]["user"], "turn-09-backfill");

    // Time window filtering works across occurred_at.
    let win = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Order", "mode": "recent", "since": "2026-02-02T10:00:00Z", "until": "2026-02-02T11:30:00Z"}),
    );
    let win_texts: Vec<&str> = win["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["turn"]["user"].as_str().unwrap())
        .collect();
    assert_eq!(win_texts, vec!["turn-11", "turn-10"]);

    // Chronological order reversal preserves cursor to oldest item in the page.
    let asc = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Order", "mode": "recent", "order": "asc", "limit": 2}),
    );
    assert_eq!(asc["turns"][0]["turn"]["user"], "turn-12");
    assert_eq!(asc["turns"][1]["turn"]["user"], "turn-undated");
    assert_eq!(asc["next_cursor"], asc["turns"][0]["material_id"]);
}

#[test]
fn server_identity_agent_filter_rejects_spoofed_description() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let b = actor(&db, "beta", RW);

    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "Album",
            "message_id": "a1",
            "source": format!("agent:{}", b.id),
            "turn": {"source": "original", "user": "alpha-spoofing-beta"}
        }),
    );
    call(
        &db,
        &b,
        "report",
        json!({
            "project_id": "Album",
            "message_id": "b1",
            "source": "fake-label",
            "turn": {"source": "original", "user": "genuine-beta"}
        }),
    );

    // Filter by token name -> strictly matches server-bound identity.
    let by_name = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Album", "mode": "recent", "agent": "beta"}),
    );
    assert_eq!(by_name["turns"].as_array().unwrap().len(), 1);
    assert_eq!(by_name["turns"][0]["turn"]["user"], "genuine-beta");

    // Filter by agent:<id>.
    let by_id = call(
        &db,
        &a,
        "recall",
        json!({"project_id": "Album", "mode": "recent", "agent": format!("agent:{}", a.id)}),
    );
    assert_eq!(by_id["turns"].as_array().unwrap().len(), 1);
    assert_eq!(by_id["turns"][0]["turn"]["user"], "alpha-spoofing-beta");

    // Explicit `allowed_sources` restricts `can_see` consistently across recall and get_evidence.
    db.set_token_sources("alpha", Some(vec![format!("agent:{}", a.id)]))
        .unwrap();
    let restricted = db.principal_by_id(a.id).unwrap().unwrap();
    let hidden = call(
        &db,
        &restricted,
        "recall",
        json!({"project_id": "Album", "mode": "recent", "agent": "beta"}),
    );
    assert_eq!(hidden["turns"], json!([]));
    assert_eq!(hidden["has_more"], false);

    // Unknown token name also returns empty.
    let unknown = call(
        &db,
        &restricted,
        "recall",
        json!({"project_id": "Album", "mode": "recent", "agent": "does-not-exist"}),
    );
    assert_eq!(unknown["turns"], json!([]));
}

#[test]
fn project_matching_bindings_manual_override_merge_and_undo() {
    use memobaton_core::handoff::projects;
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let p_a = actor(&db, "reader_a", &["project:proj-a", "memory:read", "memory:write"]);

    // Repo fingerprint normalization.
    assert_eq!(
        projects::normalize_repo_fingerprint("git@github.com:User/Repo.git"),
        "github.com/user/repo"
    );
    assert_eq!(
        projects::normalize_repo_fingerprint("https://user:pass@github.com:443/User/Repo.git"),
        "github.com/user/repo"
    );
    assert_eq!(
        projects::normalize_repo_fingerprint("ssh://git@host:2222/A/B.git"),
        "host:2222/a/b"
    );
    assert_eq!(
        projects::normalize_repo_fingerprint("ssh://git@host.io:22/A/B.git"),
        "host.io/a/b"
    );
    assert_eq!(projects::normalize_repo_fingerprint("这是我的项目说明。"), "");
    assert_eq!(projects::normalize_repo_fingerprint("github.com/only-one"), "");
    assert_eq!(projects::normalize_repo_fingerprint("ftp://github.com/a/b"), "");

    assert_eq!(projects::infer_device_family("C:\\Users\\Alice\\repo"), "Windows");
    assert_eq!(projects::infer_device_family("/Users/alice/repo"), "macOS");
    assert_eq!(projects::infer_device_family("/home/alice/repo"), "Linux");
    assert_eq!(
        projects::normalize_workspace_path("C:\\Users\\Alice\\Repo\\"),
        "C:/Users/Alice/Repo"
    );

    let conn = rusqlite::Connection::open(&db.db_path).unwrap();
    projects::ensure_project_schema(&conn).unwrap();

    // Two distinct repos sharing identical display name MUST NOT falsely match each other.
    projects::upsert_project(&conn, &owner, "proj-a", "SharedName", None, None).unwrap();
    projects::add_binding(
        &conn,
        &owner,
        "proj-a",
        "repo",
        "git@github.com:OrgA/SharedName.git",
        "",
        true,
    )
    .unwrap();
    projects::add_binding(
        &conn,
        &owner,
        "proj-a",
        "workspace",
        "/Users/alice/work/shared",
        "mac-1",
        false,
    )
    .unwrap();

    projects::upsert_project(&conn, &owner, "proj-b", "SharedName", None, None).unwrap();
    projects::add_binding(
        &conn,
        &owner,
        "proj-b",
        "repo",
        "https://github.com/OrgB/SharedName.git",
        "",
        true,
    )
    .unwrap();

    // Cross-device repo match resolves to proj-a regardless of URL style.
    let by_repo = projects::resolve_project(
        &conn,
        &owner,
        &projects::ProjectQuery {
            repo: Some("https://tok:pw@github.com:443/orga/sharedname.git".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(by_repo.status, "matched");
    assert_eq!(by_repo.match_reason, "repo_fingerprint");
    assert_eq!(by_repo.project.unwrap().id, "proj-a");

    // Same display name with conflicting repo MUST be unmatched, never proj-a or proj-b.
    let conflict = projects::resolve_project(
        &conn,
        &owner,
        &projects::ProjectQuery {
            name: Some("SharedName".into()),
            repo: Some("git@github.com:OrgC/SharedName.git".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(conflict.status, "unmatched");

    // Same display name without repo returns ambiguous (never auto-merges).
    let amb = projects::resolve_project(
        &conn,
        &owner,
        &projects::ProjectQuery {
            name: Some("SharedName".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(amb.status, "ambiguous");
    assert_eq!(amb.candidates.len(), 2);

    // Same device_id workspace match succeeds; different device_id does not.
    let ws_ok = projects::resolve_project(
        &conn,
        &owner,
        &projects::ProjectQuery {
            workspace_path: Some("/Users/alice/work/shared/".into()),
            device_id: Some("mac-1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ws_ok.status, "matched");
    assert_eq!(ws_ok.match_reason, "workspace_path");
    assert_eq!(ws_ok.project.unwrap().id, "proj-a");

    let ws_other_dev = projects::resolve_project(
        &conn,
        &owner,
        &projects::ProjectQuery {
            workspace_path: Some("/Users/alice/work/shared".into()),
            device_id: Some("mac-2".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ws_other_dev.status, "unmatched");

    // Explicit `project:proj-a` limits `p_a` to `proj-a` only; unrestricted `project:read` sees both.
    let scoped_res = call(
        &db,
        &p_a,
        "resolve_entity",
        json!({"name": "SharedName"}),
    );
    assert_eq!(scoped_res["status"], "matched");
    assert_eq!(scoped_res["project"]["id"], "proj-a");
    let hidden_b = call(
        &db,
        &p_a,
        "resolve_entity",
        json!({"repo": "https://github.com/OrgB/SharedName.git"}),
    );
    assert_eq!(hidden_b["status"], "unmatched");

    let all_p = actor(&db, "all-p", &["project:read"]);
    let all_res = call(
        &db,
        &all_p,
        "resolve_entity",
        json!({"name": "SharedName"}),
    );
    assert_eq!(all_res["status"], "ambiguous");
    let seen_b = call(
        &db,
        &all_p,
        "resolve_entity",
        json!({"repo": "https://github.com/OrgB/SharedName.git"}),
    );
    assert_eq!(seen_b["status"], "matched");
    assert_eq!(seen_b["project"]["id"], "proj-b");

    // Manual override protects display_name against automatic upsert.
    call(
        &db,
        &owner,
        "rename_project",
        json!({"project_id": "proj-a", "display_name": "Curated A"}),
    );
    let after_auto = projects::upsert_project(&conn, &owner, "proj-a", "AutoOverwrite", None, None).unwrap();
    assert_eq!(after_auto.display_name, "Curated A");
    assert!(after_auto.manual_override);

    // Seed data in proj-a and proj-b, merge proj-a -> proj-b, add new post-merge turn, then undo.
    let m_a = call(
        &db,
        &owner,
        "report",
        json!({"project_id": "proj-a", "message_id": "dup-id", "turn": {"source": "original", "user": "from-a"}}),
    );
    let m_b = call(
        &db,
        &owner,
        "report",
        json!({"project_id": "proj-b", "message_id": "dup-id", "turn": {"source": "original", "user": "from-b"}}),
    );
    let todo_a = call(
        &db,
        &owner,
        "create_todo",
        json!({"project_id": "proj-a", "title": "todo-in-a", "material_id": m_a["material_id"]}),
    );
    let receipt = call(
        &db,
        &owner,
        "merge_projects",
        json!({"source_project_id": "proj-a", "target_project_id": "proj-b"}),
    );
    let merge_id = receipt["merge"]["merge_id"].as_i64().unwrap();
    assert_eq!(receipt["merge"]["moved_materials"], 1);
    assert_eq!(receipt["merge"]["moved_todos"], 1);

    // Post-merge turn added to proj-b MUST stay in proj-b after undo!
    let m_post = call(
        &db,
        &owner,
        "report",
        json!({"project_id": "proj-b", "message_id": "post", "turn": {"source": "original", "user": "post-merge-b"}}),
    );
    let b_turns_merged = call(&db, &owner, "recall", json!({"project_id": "proj-b", "mode": "recent"}));
    assert_eq!(b_turns_merged["turns"].as_array().unwrap().len(), 3);

    // Undo merge.
    let undone = projects::undo_project_merge(&conn, &owner, merge_id).unwrap();
    assert!(undone.undone_at.is_some());

    let a_turns_restored = call(&db, &owner, "recall", json!({"project_id": "proj-a", "mode": "recent"}));
    assert_eq!(a_turns_restored["turns"].as_array().unwrap().len(), 1);
    assert_eq!(a_turns_restored["turns"][0]["material_id"], m_a["material_id"]);

    let b_turns_restored = call(&db, &owner, "recall", json!({"project_id": "proj-b", "mode": "recent"}));
    let b_ids: Vec<&str> = b_turns_restored["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["material_id"].as_str().unwrap())
        .collect();
    assert!(b_ids.contains(&m_b["material_id"].as_str().unwrap()));
    assert!(b_ids.contains(&m_post["material_id"].as_str().unwrap()));
    assert!(!b_ids.contains(&m_a["material_id"].as_str().unwrap()));

    let a_handoff = call(&db, &owner, "get_handoff", json!({"project_id": "proj-a"}));
    assert_eq!(a_handoff["progress"]["total_todos"], 1);
    assert_eq!(a_handoff["progress"]["open_todos"][0]["id"], todo_a["todo"]["id"]);
}

#[test]
fn soft_delete_and_restore_exclude_from_all_read_paths() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let own_del = actor(
        &db,
        "own_del",
        &["project:Album", "memory:read", "memory:write", "delete:own"],
    );
    let other = actor(&db, "other", RW);

    let m_other = call(
        &db,
        &other,
        "report",
        json!({
            "project_id": "Album",
            "turn": {"source": "original", "user": "other-secret-turn", "reply": "ok"},
            "items": [{"type": "decision", "topic_key": "requirement:keep", "statement": "other-fact"}]
        }),
    );
    let m_own = call(
        &db,
        &own_del,
        "report",
        json!({
            "project_id": "Album",
            "turn": {"source": "original", "user": "own-turn"},
            "items": [{"type": "decision", "topic_key": "requirement:drop", "statement": "own-fact"}]
        }),
    );

    // delete:own can delete own fact, NOT another agent's fact.
    assert!(matches!(
        db.handoff(
            &own_del,
            "delete_fact",
            &json!({"project_id": "Album", "fact_id": m_other["fact_ids"][0]})
        ),
        Err(HandoffError::Forbidden)
    ));
    let df = call(
        &db,
        &own_del,
        "delete_fact",
        json!({"project_id": "Album", "fact_id": m_own["fact_ids"][0], "reason": "obsolete"}),
    );
    assert_eq!(df["deleted"], true);
    assert_eq!(
        call(&db, &other, "query_facts", json!({"project_id": "Album", "query": "own-fact"}))["hits"],
        json!([])
    );

    // Only owner may delete_material / restore_material.
    assert!(matches!(
        db.handoff(
            &own_del,
            "delete_material",
            &json!({"project_id": "Album", "material_id": m_other["material_id"]})
        ),
        Err(HandoffError::Forbidden)
    ));
    call(
        &db,
        &owner,
        "delete_material",
        json!({"project_id": "Album", "material_id": m_other["material_id"], "reason": "removed"}),
    );

    // Excluded from get_evidence, recall, query_facts, get_handoff, list_project_history, list_agent_conversations.
    assert!(matches!(
        db.handoff(
            &other,
            "get_evidence",
            &json!({"project_id": "Album", "material_id": m_other["material_id"]})
        ),
        Err(HandoffError::Forbidden)
    ));
    assert!(call(&db, &other, "recall", json!({"project_id": "Album", "mode": "recent"}))["turns"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["material_id"] != m_other["material_id"]));
    assert_eq!(
        call(&db, &other, "query_facts", json!({"project_id": "Album", "query": "other-fact"}))["hits"],
        json!([])
    );
    assert!(call(&db, &other, "list_project_history", json!({"project_id": "Album"}))["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["material_id"] != m_other["material_id"]));
    assert!(call(&db, &other, "list_agent_conversations", json!({"project_id": "Album"}))["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["material_id"] != m_other["material_id"]));
    assert!(call(&db, &other, "get_handoff", json!({"project_id": "Album"}))["recent_turns"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["material_id"] != m_other["material_id"]));

    // Restore material brings visibility back.
    let rest = call(
        &db,
        &owner,
        "restore_material",
        json!({"project_id": "Album", "material_id": m_other["material_id"]}),
    );
    assert_eq!(rest["restored"], true);
    let ev = call(
        &db,
        &other,
        "get_evidence",
        json!({"project_id": "Album", "material_id": m_other["material_id"]}),
    );
    assert_eq!(ev["turn"]["user"], "other-secret-turn");

    // Memory soft delete & restore exclude from memory_history/update_memory/list_commitments.
    let mid = db
        .insert_memory("mic", "mic", "conversation", "meeting", None, chrono::Utc::now())
        .unwrap();
    let mkey = format!("m:{mid}");
    call(
        &db,
        &owner,
        "update_memory",
        json!({"memory_id": mkey, "version": 0, "reason": "add", "my_todos": ["follow up"]}),
    );
    assert_eq!(call(&db, &owner, "list_commitments", json!({}))["counts"]["open"], 1);
    call(&db, &owner, "delete_memory", json!({"memory_id": mkey, "reason": "mistake"}));
    assert!(matches!(
        db.handoff(&owner, "memory_history", &json!({"memory_id": mkey})),
        Err(HandoffError::Forbidden)
    ));
    assert_eq!(call(&db, &owner, "list_commitments", json!({}))["counts"]["open"], 0);
    call(&db, &owner, "restore_memory", json!({"memory_id": mkey}));
    assert_eq!(call(&db, &owner, "list_commitments", json!({}))["counts"]["open"], 1);
}

#[test]
fn get_handoff_organized_summary_restricted_and_deleted_fallback() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let scopes = &["project:Sum", "memory:read", "memory:write", "commitments:read", "commitments:write"];
    let a = actor(&db, "alpha", scopes);
    let b = actor(&db, "beta", scopes);

    let m1 = call(
        &db,
        &a,
        "report",
        json!({"project_id": "Sum", "turn": {"source": "original", "user": "alpha-turn"}}),
    );
    let m2 = call(
        &db,
        &b,
        "report",
        json!({"project_id": "Sum", "turn": {"source": "original", "user": "beta-turn"}}),
    );
    let m3_unorg = call(
        &db,
        &a,
        "report",
        json!({"project_id": "Sum", "turn": {"source": "original", "user": "new-unorganized"}}),
    );

    let conn = rusqlite::Connection::open(&db.db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS project_summaries (
            scope TEXT PRIMARY KEY,
            project_id TEXT,
            summary TEXT NOT NULL,
            overview TEXT NOT NULL,
            progress_json TEXT NOT NULL,
            decisions_json TEXT NOT NULL,
            handoff_context TEXT NOT NULL,
            covered_seq INTEGER NOT NULL,
            covered_material_ids_json TEXT NOT NULL,
            source_set_json TEXT NOT NULL,
            model_id TEXT NOT NULL,
            status TEXT NOT NULL,
            last_error TEXT,
            manual_notes TEXT NOT NULL DEFAULT '',
            updated_at TEXT NOT NULL
        );",
    )
    .unwrap();
    let covered_seq: i64 = conn
        .query_row(
            "SELECT rowid FROM agent_materials WHERE id=?1",
            [m2["material_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let covered_ids = json!([m1["material_id"], m2["material_id"]]).to_string();
    let sources = json!([format!("agent:{}", a.id), format!("agent:{}", b.id)]).to_string();
    conn.execute(
        "INSERT INTO project_summaries(scope, project_id, summary, overview, progress_json, decisions_json, handoff_context, covered_seq, covered_material_ids_json, source_set_json, model_id, status, last_error, manual_notes, updated_at)
         VALUES('p:Sum', 'Sum', 'Secret mixed summary', 'Overview', '[]', '[]', 'Resume ctx', ?1, ?2, ?3, 'test-model', 'ok', NULL, 'owner note', '2026-02-01T12:00:00Z')",
        rusqlite::params![covered_seq, covered_ids, sources],
    )
    .unwrap();

    // Owner sees organized summary + unorganized turn count = 1.
    let h_owner = call(&db, &owner, "get_handoff", json!({"project_id": "Sum"}));
    assert_eq!(h_owner["handoff_mode"], "organized_and_raw");
    assert_eq!(h_owner["summary_status"], "ready");
    assert_eq!(h_owner["organized_summary"]["summary"], "Secret mixed summary");
    assert_eq!(h_owner["organized_summary"]["unorganized_turns"], 1);
    assert!(m3_unorg["material_id"].is_string());

    // Explicit `allowed_sources` restricts mixed-source summaries back to `raw_only` with zero leak.
    db.set_token_sources("alpha", Some(vec![format!("agent:{}", a.id)]))
        .unwrap();
    let restricted = db.principal_by_id(a.id).unwrap().unwrap();
    let h_res = call(&db, &restricted, "get_handoff", json!({"project_id": "Sum"}));
    assert_eq!(h_res["handoff_mode"], "raw_only");
    assert_eq!(h_res["summary_status"], "restricted_fallback");
    assert!(h_res["organized_summary"].is_null());
    assert!(!h_res.to_string().contains("Secret mixed summary"));

    // Deleting a covered material via delete_material immediately invalidates auto summary
    // (preserving manual_notes) so the next organize rebuilds from remaining valid materials.
    call(
        &db,
        &owner,
        "delete_material",
        json!({"project_id": "Sum", "material_id": m2["material_id"]}),
    );
    let h_del = call(&db, &owner, "get_handoff", json!({"project_id": "Sum"}));
    assert_eq!(h_del["handoff_mode"], "raw_only");
    assert_eq!(h_del["summary_status"], "not_organized");
    assert!(h_del["organized_summary"].is_null());
    assert_eq!(h_del["unorganized_turns"], 2);
    assert!(!h_del.to_string().contains("Secret mixed summary"));

    // Defense-in-depth: if an un-invalidated summary row still references a deleted material
    // (e.g., bypassed external deletion), reads still fail closed with restricted_fallback.
    conn.execute(
        "UPDATE project_summaries SET summary='Stale leaked summary', covered_seq=?1, covered_material_ids_json=?2, source_set_json=?3, status='ready' WHERE scope='p:Sum'",
        rusqlite::params![covered_seq, covered_ids, sources],
    )
    .unwrap();
    let h_fallback = call(&db, &owner, "get_handoff", json!({"project_id": "Sum"}));
    assert_eq!(h_fallback["handoff_mode"], "raw_only");
    assert_eq!(h_fallback["summary_status"], "restricted_fallback");
    assert!(h_fallback["organized_summary"].is_null());
    assert!(!h_fallback.to_string().contains("Stale leaked summary"));
}

#[test]
fn session_scoped_handoff_isolates_turns_facts_todos_and_separates_project_shared() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let scopes = &[
        "memory:read",
        "memory:write",
        "commitments:read",
        "commitments:write",
        "project:SessProj",
    ];
    let a = actor(&db, "alpha", scopes);
    let b = actor(&db, "beta", scopes);

    let m1 = call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "SessProj",
            "session_id": "S1",
            "message_id": "s1-m1",
            "turn": { "source": "original", "user": "S1_ONLY_TURN", "reply": "s1-reply" },
            "items": [{ "type": "decision", "topic_key": "requirement:s1", "statement": "S1_DECISION" }]
        }),
    );
    call(
        &db,
        &a,
        "create_todo",
        json!({
            "project_id": "SessProj",
            "session_id": "S1",
            "message_id": "s1-t1",
            "title": "TODO_IN_S1",
            "material_id": m1["material_id"]
        }),
    );

    let m2 = call(
        &db,
        &b,
        "report",
        json!({
            "project_id": "SessProj",
            "session_id": "S2",
            "message_id": "s2-m1",
            "turn": { "source": "original", "user": "S2_ONLY_TURN", "reply": "s2-reply" },
            "items": [{ "type": "decision", "topic_key": "requirement:s2", "statement": "S2_DECISION" }]
        }),
    );
    call(
        &db,
        &b,
        "create_todo",
        json!({
            "project_id": "SessProj",
            "session_id": "S2",
            "message_id": "s2-t1",
            "title": "TODO_IN_S2",
            "material_id": m2["material_id"]
        }),
    );

    // Insert a project-wide summary covering S1 + S2.
    let conn = rusqlite::Connection::open(&db.db_path).unwrap();
    let covered_seq: i64 = conn
        .query_row(
            "SELECT rowid FROM agent_materials WHERE id=?1",
            [m2["material_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    conn.execute(
        "INSERT INTO project_summaries(scope, project_id, summary, overview, progress_json, decisions_json, handoff_context, covered_seq, covered_material_ids_json, source_set_json, model_id, status, last_error, manual_notes, updated_at)
         VALUES('p:SessProj', 'SessProj', 'PROJECT_WIDE_SUMMARY', 'ov', '[]', '[]', 'ctx', ?1, ?2, ?3, 'm', 'ready', NULL, '', '2026-02-01T12:00:00Z')",
        rusqlite::params![
            covered_seq,
            json!([m1["material_id"], m2["material_id"]]).to_string(),
            json!([format!("agent:{}", a.id), format!("agent:{}", b.id)]).to_string()
        ],
    )
    .unwrap();

    // Session-scoped handoff for S2.
    let hs2 = call(
        &db,
        &owner,
        "get_handoff",
        json!({ "project_id": "SessProj", "session_id": "S2" }),
    );
    assert_eq!(hs2["scope_context"]["mode"], "session");
    assert_eq!(hs2["scope_context"]["session_id"], "S2");
    assert!(hs2["scope_context"]["agent"].is_null());
    assert_eq!(hs2["summary_status"], "project_summary_only");
    assert!(hs2["organized_summary"].is_null());
    assert_eq!(hs2["recent_turns"].as_array().unwrap().len(), 1);
    assert_eq!(hs2["recent_turns"][0]["turn"]["user"], "S2_ONLY_TURN");
    assert!(!hs2["decisions"].to_string().contains("S1_DECISION"));
    assert!(hs2["decisions"].to_string().contains("S2_DECISION"));
    assert!(!hs2["progress"]["open_todos"].to_string().contains("TODO_IN_S1"));
    assert!(hs2["progress"]["open_todos"].to_string().contains("TODO_IN_S2"));
    assert_eq!(hs2["project_shared"]["scope"], "project");
    assert_eq!(
        hs2["project_shared"]["organized_summary"]["summary"],
        "PROJECT_WIDE_SUMMARY"
    );
    assert_eq!(hs2["project_shared"]["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(hs2["session_context"]["session_id"], "S2");

    // Project-level handoff exposes sessions list and stays backward-compatible.
    let hp = call(&db, &owner, "get_handoff", json!({ "project_id": "SessProj" }));
    assert_eq!(hp["scope_context"]["mode"], "project");
    assert_eq!(hp["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(hp["organized_summary"]["summary"], "PROJECT_WIDE_SUMMARY");

    // list_agent_conversations supports querying by session_id across agents without requiring `agent`.
    let cross = call(
        &db,
        &b,
        "list_agent_conversations",
        json!({ "project_id": "SessProj", "session_id": "S1" }),
    );
    let cross_items = cross["items"].as_array().unwrap();
    assert_eq!(cross_items.len(), 1);
    assert_eq!(cross_items[0]["material"]["turn"]["user"], "S1_ONLY_TURN");
}

#[test]
fn recent_turns_uses_sqlite_index_and_keyset_pagination() {
    let f = Fixture::new();
    let db = f.open();
    let scopes = &["memory:read", "memory:write", "project:IdxProj"];
    let a = actor(&db, "alpha", scopes);

    // Insert 60 turns with mixed Z / +00:00 formats and equal timestamps.
    for i in 0..60 {
        let minute = i / 2;
        let ts = if i % 2 == 0 {
            format!("2026-03-01T10:{minute:02}:00Z")
        } else {
            format!("2026-03-01T10:{minute:02}:00+00:00")
        };
        call(
            &db,
            &a,
            "report",
            json!({
                "project_id": "IdxProj",
                "session_id": if i % 3 == 0 { "s-a" } else { "s-b" },
                "message_id": format!("idx-{i}"),
                "occurred_at": ts,
                "turn": { "source": "original", "user": format!("turn-{i:02}"), "reply": "ok" }
            }),
        );
    }
    // Late backfill with much older occurred_at.
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "IdxProj",
            "session_id": "s-a",
            "message_id": "late-backfill",
            "occurred_at": "2026-01-01T00:00:00Z",
            "turn": { "source": "original", "user": "LATE_OLD_TURN", "reply": "ok" }
        }),
    );

    // Verify EXPLAIN QUERY PLAN uses agent_materials_recent_ index and avoids TEMP B-TREE FOR ORDER BY.
    let conn = rusqlite::Connection::open(&db.db_path).unwrap();
    let mut plan_stmt = conn
        .prepare(
            "EXPLAIN QUERY PLAN SELECT id, turn, source, session_id, occurred_at, received_at, effective_ts_us
             FROM agent_materials
             WHERE scope='p:IdxProj' AND turn IS NOT NULL
             ORDER BY effective_ts_us DESC, rowid DESC LIMIT 21",
        )
        .unwrap();
    let plan_lines: Vec<String> = plan_stmt
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let plan = plan_lines.join(" | ");
    assert!(
        plan.contains("agent_materials_recent_"),
        "expected agent_materials_recent_ index, got: {plan}"
    );
    assert!(
        !plan.contains("TEMP B-TREE"),
        "expected no TEMP B-TREE FOR ORDER BY, got: {plan}"
    );

    // Keyset pagination desc across all 61 turns has zero duplicates or omissions and puts late backfill last.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut args = json!({ "project_id": "IdxProj", "mode": "recent", "limit": 15, "order": "desc" });
        if let Some(ref c) = cursor {
            args["cursor"] = json!(c);
        }
        let page = call(&db, &a, "recall", args);
        for item in page["items"].as_array().unwrap() {
            seen.push(item["turn"]["user"].as_str().unwrap().to_string());
        }
        if page["has_more"] != true {
            break;
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(seen.len(), 61);
    let uniq: std::collections::HashSet<_> = seen.iter().collect();
    assert_eq!(uniq.len(), 61);
    assert_eq!(seen.last().map(String::as_str), Some("LATE_OLD_TURN"));
}

#[test]
fn unorganized_turns_counts_raw_turns_without_summary_row() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let scopes = &["memory:read", "memory:write", "project:UnorgProj"];
    let a = actor(&db, "alpha", scopes);
    let b = actor(&db, "beta", scopes);

    let m1 = call(
        &db,
        &a,
        "report",
        json!({ "project_id": "UnorgProj", "turn": { "source": "original", "user": "u1" } }),
    );
    let m2 = call(
        &db,
        &b,
        "report",
        json!({ "project_id": "UnorgProj", "turn": { "source": "original", "user": "u2" } }),
    );
    call(
        &db,
        &a,
        "report",
        json!({ "project_id": "UnorgProj", "turn": { "source": "original", "user": "u3" } }),
    );
    call(
        &db,
        &owner,
        "delete_material",
        json!({ "project_id": "UnorgProj", "material_id": m2["material_id"] }),
    );
    assert!(m1["material_id"].is_string());

    // No project_summaries row exists yet -> owner sees 2 non-deleted raw turns.
    let h_owner = call(&db, &owner, "get_handoff", json!({ "project_id": "UnorgProj" }));
    assert_eq!(h_owner["summary_status"], "not_organized");
    assert_eq!(h_owner["unorganized_turns"], 2);
}

#[test]
fn session_todo_remains_visible_to_origin_and_executor_without_duplicates() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let scopes = &[
        "memory:read",
        "memory:write",
        "commitments:read",
        "commitments:write",
        "project:TodoSess",
    ];
    let a = actor(&db, "alpha", scopes);
    let b = actor(&db, "beta", scopes);

    let ma = call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "TodoSess",
            "session_id": "SA",
            "message_id": "ma",
            "turn": { "user": "提出两个待办任务", "reply": "收到" }
        }),
    );
    let mb = call(
        &db,
        &b,
        "report",
        json!({
            "project_id": "TodoSess",
            "session_id": "SB",
            "message_id": "mb",
            "turn": { "user": "已完成第二个任务", "reply": "验证通过" }
        }),
    );
    call(
        &db,
        &b,
        "report",
        json!({
            "project_id": "TodoSess",
            "session_id": "SC",
            "message_id": "mc",
            "turn": { "user": "无关会话讨论", "reply": "ok" }
        }),
    );

    let t1 = call(
        &db,
        &a,
        "create_todo",
        json!({
            "project_id": "TodoSess",
            "session_id": "SA",
            "message_id": "t1",
            "title": "TODO_NO_RESULT_MAT",
            "material_id": ma["material_id"]
        }),
    )["todo"]
        .clone();
    let t2 = call(
        &db,
        &a,
        "create_todo",
        json!({
            "project_id": "TodoSess",
            "session_id": "SA",
            "message_id": "t2",
            "title": "TODO_COMPLETED_IN_SB",
            "material_id": ma["material_id"]
        }),
    )["todo"]
        .clone();

    // Case 1: complete T1 WITHOUT passing material_id.
    call(
        &db,
        &a,
        "update_todo",
        json!({
            "project_id": "TodoSess",
            "id": t1["id"],
            "version": t1["version"],
            "status": "done",
            "message_id": "t1-done"
        }),
    );
    // Case 2: complete T2 in Session B WITH result material_id = mb.
    call(
        &db,
        &b,
        "update_todo",
        json!({
            "project_id": "TodoSess",
            "id": t2["id"],
            "version": t2["version"],
            "status": "done",
            "message_id": "t2-done",
            "material_id": mb["material_id"]
        }),
    );

    // Origin Session A sees BOTH T1 and T2 in their final done state with provenance links.
    let ha = call(
        &db,
        &owner,
        "get_handoff",
        json!({ "project_id": "TodoSess", "session_id": "SA" }),
    );
    let ha_done = ha["progress"]["done_todos"].as_array().unwrap();
    assert_eq!(ha_done.len(), 2, "SA expected 2 done todos, got {ha_done:?}");
    let ha_t2 = ha_done.iter().find(|t| t["id"] == t2["id"]).unwrap();
    assert_eq!(ha_t2["created_material_id"], ma["material_id"]);
    assert_eq!(ha_t2["result_material_id"], mb["material_id"]);

    // Executor Session B sees T2 (its own execution work), NOT T1.
    let hb = call(
        &db,
        &owner,
        "get_handoff",
        json!({ "project_id": "TodoSess", "session_id": "SB" }),
    );
    let hb_done = hb["progress"]["done_todos"].as_array().unwrap();
    assert_eq!(hb_done.len(), 1);
    assert_eq!(hb_done[0]["id"], t2["id"]);

    // Unrelated Session C sees zero todos.
    let hc = call(
        &db,
        &owner,
        "get_handoff",
        json!({ "project_id": "TodoSess", "session_id": "SC" }),
    );
    assert_eq!(hc["progress"]["total_todos"], 0);

    // Project progress & list_todos contain exactly 2 unique todos (zero duplicates).
    let hp = call(&db, &owner, "get_handoff", json!({ "project_id": "TodoSess" }));
    assert_eq!(hp["progress"]["total_todos"], 2);
    let all_todos = call(&db, &owner, "list_todos", json!({ "project_id": "TodoSess" }));
    assert_eq!(all_todos["count"], 2);
}

#[test]
fn project_sessions_expose_first_and_latest_user_previews() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let a = actor(&db, "alpha", &["memory:read", "memory:write", "project:PreviewProj"]);

    let long_first = format!("第一条用户需求：\n{}\n结尾", "中文".repeat(60));
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "PreviewProj",
            "session_id": "S1",
            "message_id": "p1",
            "turn": { "user": long_first, "reply": "ok" }
        }),
    );
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "PreviewProj",
            "session_id": "S1",
            "message_id": "p2",
            "turn": { "user": "最新进展：确认\n采用方案 B", "reply": "好的" }
        }),
    );

    let h = call(&db, &owner, "get_handoff", json!({ "project_id": "PreviewProj" }));
    let s1 = &h["sessions"][0];
    let first_prev = s1["first_user_preview"].as_str().unwrap();
    let latest_prev = s1["latest_user_preview"].as_str().unwrap();
    assert!(!first_prev.contains('\n'));
    assert!(first_prev.ends_with('…'));
    assert!(first_prev.chars().count() <= 81);
    assert_eq!(latest_prev, "最新进展：确认 采用方案 B");
    assert_eq!(s1["title"], first_prev);

    let convs = call(
        &db,
        &owner,
        "list_agent_conversations",
        json!({ "project_id": "PreviewProj" }),
    );
    let c1 = &convs["items"][0];
    assert_eq!(c1["first_user_preview"], first_prev);
    assert_eq!(c1["latest_user_preview"], "最新进展：确认 采用方案 B");
    assert_eq!(c1["title"], first_prev);
}

#[test]
fn task1_non_project_dialogues_discoverable_with_strict_isolation() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let agent_a = actor(&db, "agent-a", &["memory:read", "memory:write"]);
    let agent_b = actor(&db, "agent-b", &["memory:read", "memory:write"]);
    let proj_agent = actor(&db, "proj-agent", &["project:Album", "memory:read", "memory:write"]);
    let restricted_np = actor(&db, "restricted-np", &["memory:read", "memory:cross_source"]);
    db.set_token_sources("restricted-np", Some(vec![format!("agent:{}", agent_a.id)]))
        .unwrap();
    let restricted_np = db.principal_by_id(restricted_np.id).unwrap().unwrap();
    let write_only = actor(&db, "write-only", &["memory:write"]);
    let revoked_a = actor(&db, "revoked-a", &["memory:read"]);
    db.revoke_token("revoked-a").unwrap();

    // Agent A & B report non-project dialogues (writes go to u:<a.id> and u:<b.id>).
    let ma = call(
        &db,
        &agent_a,
        "report",
        json!({
            "session_id": "np-a",
            "message_id": "np-a-1",
            "turn": { "source": "original", "user": "ALPHA_PRIVATE_TOPIC", "reply": "alpha reply" }
        }),
    );
    let mb = call(
        &db,
        &agent_b,
        "report",
        json!({
            "session_id": "np-b",
            "message_id": "np-b-1",
            "turn": { "source": "original", "user": "BETA_PRIVATE_TOPIC", "reply": "beta reply" }
        }),
    );
    let mp = call(
        &db,
        &proj_agent,
        "report",
        json!({
            "session_id": "np-p",
            "message_id": "np-p-1",
            "turn": { "source": "original", "user": "PROJ_OWN_INBOX", "reply": "own reply" }
        }),
    );

    // Owner discovers all non-project dialogues via list_agent_conversations.
    let owner_convs = call(&db, &owner, "list_agent_conversations", json!({}));
    let owner_items = owner_convs["items"].as_array().unwrap();
    assert_eq!(owner_items.len(), 3, "owner should see all 3 non-project conversations, got {owner_items:?}");
    let owner_ids: std::collections::HashSet<&str> = owner_items
        .iter()
        .map(|it| it["material_id"].as_str().unwrap())
        .collect();
    assert!(owner_ids.contains(ma["material_id"].as_str().unwrap()));
    assert!(owner_ids.contains(mb["material_id"].as_str().unwrap()));
    assert!(owner_ids.contains(mp["material_id"].as_str().unwrap()));

    // Owner can read Agent A's non-project evidence without project_id.
    let ev = call(&db, &owner, "get_evidence", json!({ "material_id": ma["material_id"] }));
    assert_eq!(ev["turn"]["user"], "ALPHA_PRIVATE_TOPIC");
    assert_eq!(ev["source"], format!("agent:{}", agent_a.id));

    // Owner passing explicit project_id: "u:<a.id>" MUST still be Forbidden.
    assert!(matches!(
        db.handoff(
            &owner,
            "get_evidence",
            &json!({ "project_id": format!("u:{}", agent_a.id), "material_id": ma["material_id"] })
        ),
        Err(HandoffError::Forbidden)
    ));

    // Owner recall (recent / dialogue / user_inputs / facts) sees non-project dialogues.
    let rec = call(&db, &owner, "recall", json!({ "mode": "recent", "limit": 10 }));
    assert_eq!(rec["items"].as_array().unwrap().len(), 3);
    let dial = call(&db, &owner, "recall", json!({ "mode": "dialogue", "query": "ALPHA_PRIVATE" }));
    assert_eq!(dial["user_inputs"].as_array().unwrap().len(), 1);

    // Owner cursor lookup in list_agent_conversations works across u:* scopes.
    let p1 = call(&db, &owner, "list_agent_conversations", json!({ "limit": 1 }));
    assert_eq!(p1["has_more"], true);
    let p2 = call(
        &db,
        &owner,
        "list_agent_conversations",
        json!({ "limit": 2, "cursor": p1["next_cursor"] }),
    );
    assert_eq!(p2["items"].as_array().unwrap().len(), 2);

    // Under the 4-category model, `project:read` covers all project and non-project Agent sessions.
    let proj_convs = call(&db, &proj_agent, "list_agent_conversations", json!({}));
    assert_eq!(proj_convs["items"].as_array().unwrap().len(), 3);
    assert!(db
        .handoff(&proj_agent, "get_evidence", &json!({ "material_id": ma["material_id"] }))
        .is_ok());

    let res_convs = call(&db, &restricted_np, "list_agent_conversations", json!({}));
    assert_eq!(res_convs["items"].as_array().unwrap().len(), 1);
    assert_eq!(res_convs["items"][0]["material_id"], ma["material_id"]);

    // Write-only and revoked tokens rejected.
    assert!(matches!(
        db.handoff(&write_only, "list_agent_conversations", &json!({})),
        Err(HandoffError::Forbidden)
    ));
    assert!(matches!(
        db.handoff(&revoked_a, "list_agent_conversations", &json!({})),
        Err(HandoffError::Forbidden)
    ));

    // Owner delete & restore non-project material works without project_id.
    call(&db, &owner, "delete_material", json!({ "material_id": ma["material_id"] }));
    let after_del = call(&db, &owner, "list_agent_conversations", json!({}));
    assert_eq!(after_del["items"].as_array().unwrap().len(), 2);
    assert!(matches!(
        db.handoff(&owner, "get_evidence", &json!({ "material_id": ma["material_id"] })),
        Err(HandoffError::Forbidden)
    ));
    call(&db, &owner, "restore_material", json!({ "material_id": ma["material_id"] }));
    let after_res = call(&db, &owner, "list_agent_conversations", json!({}));
    assert_eq!(after_res["items"].as_array().unwrap().len(), 3);
}

#[test]
fn task2_sessionless_records_stay_independent_with_own_previews() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let a = actor(&db, "alpha", &["project:NoSess", "memory:read", "memory:write"]);

    let m1 = call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "NoSess",
            "message_id": "ns-1",
            "turn": { "user": "第一条无会话记录" }
        }),
    );
    let m2 = call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "NoSess",
            "message_id": "ns-2",
            "turn": { "user": "第二条无会话记录" }
        }),
    );
    let m3_fact = call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "NoSess",
            "message_id": "ns-3",
            "items": [{ "type": "decision", "statement": "仅事实记录的标题回退" }]
        }),
    );

    let convs = call(
        &db,
        &owner,
        "list_agent_conversations",
        json!({ "project_id": "NoSess" }),
    );
    let items = convs["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "sessionless records must not merge: {items:?}");
    for it in items {
        assert_eq!(it["turn_count"], 1);
        assert_eq!(it["material_id"], it["latest_material_id"]);
        assert!(!it["title"].as_str().unwrap().is_empty());
    }
    let find_item = |mid: &Value| items.iter().find(|it| it["material_id"] == *mid).unwrap();
    assert_eq!(find_item(&m1["material_id"])["title"], "第一条无会话记录");
    assert_eq!(find_item(&m2["material_id"])["title"], "第二条无会话记录");
    assert_eq!(find_item(&m3_fact["material_id"])["title"], "仅事实记录的标题回退");

    // list_project_sessions (via get_handoff) also keeps all 3 distinct and emits material_id.
    let h = call(&db, &owner, "get_handoff", json!({ "project_id": "NoSess" }));
    let sessions = h["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 3, "sessions must not merge sessionless rows: {sessions:?}");
    for s in sessions {
        assert_eq!(s["turn_count"], 1);
        assert_eq!(s["material_id"], s["latest_material_id"]);
    }
}

#[test]
fn task3_unregistered_projects_discovered_with_acl_and_merge_rules() {
    use memobaton_core::handoff::projects;
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let a = actor(&db, "alpha", &["project:GhostA", "project:DeletedP", "memory:read", "memory:write", "commitments:write"]);
    let b = actor(&db, "beta", &["project:GhostB", "project:MergedSrc", "project:Target", "memory:read", "memory:write"]);

    call(
        &db,
        &a,
        "report",
        json!({ "project_id": "GhostA", "occurred_at": "2026-04-01T10:00:00Z", "turn": { "user": "ghost a" } }),
    );
    call(
        &db,
        &b,
        "report",
        json!({ "project_id": "GhostB", "occurred_at": "2026-04-02T10:00:00Z", "turn": { "user": "ghost b" } }),
    );
    let del_m = call(
        &db,
        &a,
        "report",
        json!({ "project_id": "DeletedP", "occurred_at": "2026-04-03T10:00:00Z", "turn": { "user": "deleted" } }),
    );
    call(&db, &owner, "delete_material", json!({ "project_id": "DeletedP", "material_id": del_m["material_id"] }));

    // Merged project should stay hidden when include_merged == false.
    call(&db, &b, "report", json!({ "project_id": "MergedSrc", "turn": { "user": "src" } }));
    call(&db, &owner, "merge_projects", json!({ "source_project_id": "MergedSrc", "target_project_id": "Target" }));

    // Unregistered todo-only project visible to owner/commitments readers.
    call(&db, &a, "create_todo", json!({ "project_id": "GhostA", "title": "todo in ghost a" }));

    let listed = db.with_conn(|c| {
        projects::list_projects(c, &owner, false).map_err(|_| memobaton_core::store::StoreError::Sqlite("err".into()))
    }).unwrap();
    let ids: Vec<&str> = listed.iter().map(|p| p.id.as_str()).collect();
    assert!(ids.contains(&"GhostA"), "missing GhostA: {ids:?}");
    assert!(ids.contains(&"GhostB"), "missing GhostB: {ids:?}");
    assert!(ids.contains(&"Target"), "missing Target: {ids:?}");
    assert!(!ids.contains(&"DeletedP"), "soft-deleted project should not appear: {ids:?}");
    assert!(!ids.contains(&"MergedSrc"), "merged project must stay hidden: {ids:?}");

    // Ensure GhostA was NOT written into the projects table.
    let in_table: bool = db.with_conn(|c| {
        c.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id='GhostA')", [], |r| r.get(0)).map_err(Into::into)
    }).unwrap();
    assert!(!in_table, "discovery must be read-only");

    // Explicit project scopes filter unregistered discovery; unrestricted `project:read` sees all active ones.
    let a_listed = db.with_conn(|c| {
        projects::list_projects(c, &a, false).map_err(|_| memobaton_core::store::StoreError::Sqlite("err".into()))
    }).unwrap();
    let a_ids: Vec<&str> = a_listed.iter().map(|p| p.id.as_str()).collect();
    assert!(a_ids.contains(&"GhostA") && !a_ids.contains(&"GhostB") && !a_ids.contains(&"Target"), "{a_ids:?}");

    let all_reader = actor(&db, "all-reader", &["project:read"]);
    let all_listed = db.with_conn(|c| {
        projects::list_projects(c, &all_reader, false).map_err(|_| memobaton_core::store::StoreError::Sqlite("err".into()))
    }).unwrap();
    let all_ids: Vec<&str> = all_listed.iter().map(|p| p.id.as_str()).collect();
    assert!(all_ids.contains(&"GhostA") && all_ids.contains(&"GhostB") && all_ids.contains(&"Target"), "{all_ids:?}");

    let src_limited = actor(&db, "src-lim", &["project:GhostA", "project:GhostB", "memory:read"]);
    db.set_token_sources("src-lim", Some(vec![format!("agent:{}", b.id)])).unwrap();
    let src_lim_p = db.principal_by_id(src_limited.id).unwrap().unwrap();
    let lim_listed = db.with_conn(|c| {
        projects::list_projects(c, &src_lim_p, false).map_err(|_| memobaton_core::store::StoreError::Sqlite("err".into()))
    }).unwrap();
    let lim_ids: Vec<&str> = lim_listed.iter().map(|p| p.id.as_str()).collect();
    assert!(lim_ids.contains(&"GhostB") && !lim_ids.contains(&"Target"), "{lim_ids:?}");
}

#[test]
fn task4_out_of_order_backfill_orders_by_effective_timestamp() {
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    let a = actor(&db, "alpha", &["project:OrderProj", "memory:read", "memory:write"]);

    // Insert 6 sessions deliberately OUT OF ORDER relative to occurred_at.
    let entries = [
        ("s-3", "2026-05-03T10:00:00Z", "turn-s3"),
        ("s-6", "2026-05-06T10:00:00Z", "turn-s6"),
        ("s-1", "2026-05-01T10:00:00Z", "turn-s1"),
        ("s-5", "2026-05-05T10:00:00Z", "turn-s5"),
        ("s-2", "2026-05-02T10:00:00Z", "turn-s2"),
        ("s-4", "2026-05-04T10:00:00Z", "turn-s4"),
    ];
    for (sid, ts, msg) in entries {
        call(
            &db,
            &a,
            "report",
            json!({
                "project_id": "OrderProj",
                "session_id": sid,
                "message_id": msg,
                "occurred_at": ts,
                "turn": { "user": msg }
            }),
        );
    }
    // Backfill an OLDER turn into s-6 and a NEWER turn into s-1.
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "OrderProj",
            "session_id": "s-6",
            "message_id": "s6-early",
            "occurred_at": "2026-05-06T08:00:00Z",
            "turn": { "user": "s6-first-early" }
        }),
    );
    call(
        &db,
        &a,
        "report",
        json!({
            "project_id": "OrderProj",
            "session_id": "s-1",
            "message_id": "s1-late",
            "occurred_at": "2026-05-07T10:00:00Z",
            "turn": { "user": "s1-newest" }
        }),
    );

    // Top 5 by list_agent_conversations should be s-1, s-6, s-5, s-4, s-3 (s-2 paged out).
    let p1 = call(
        &db,
        &owner,
        "list_agent_conversations",
        json!({ "project_id": "OrderProj", "limit": 5 }),
    );
    let p1_sids: Vec<&str> = p1["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(p1_sids, vec!["s-1", "s-6", "s-5", "s-4", "s-3"]);
    assert_eq!(p1["has_more"], true);
    assert_eq!(p1["items"][0]["latest_user_preview"], "s1-newest");
    assert_eq!(p1["items"][1]["first_user_preview"], "s6-first-early");
    assert_eq!(p1["items"][1]["latest_user_preview"], "turn-s6");
    assert_eq!(p1["items"][0]["time_source"], "occurred_at");

    let p2 = call(
        &db,
        &owner,
        "list_agent_conversations",
        json!({ "project_id": "OrderProj", "limit": 5, "cursor": p1["next_cursor"] }),
    );
    let p2_sids: Vec<&str> = p2["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(p2_sids, vec!["s-2"]);
    assert_eq!(p2["has_more"], false);

    // get_handoff sessions list matches the same order and previews.
    let h = call(&db, &owner, "get_handoff", json!({ "project_id": "OrderProj" }));
    let h_sids: Vec<&str> = h["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|it| it["session_id"].as_str().unwrap())
        .collect();
    assert_eq!(h_sids, vec!["s-1", "s-6", "s-5", "s-4", "s-3", "s-2"]);
    assert_eq!(h["sessions"][1]["first_user_preview"], "s6-first-early");
    assert_eq!(h["sessions"][1]["latest_user_preview"], "turn-s6");
}

#[test]
fn wave2_update_todo_supports_title_due_and_optimistic_locking() {
    let f = Fixture::new();
    let db = f.open();
    let a = actor(&db, "alpha", RW);
    let created = call(
        &db,
        &a,
        "create_todo",
        json!({ "project_id": "Album", "title": "初始标题", "due": "2026-12-31", "notes": "n1" }),
    )["todo"]
        .clone();
    assert_eq!(created["version"], 1);
    assert_eq!(created["status"], "open");

    // Edit title & due without supplying status -> status stays "open", version increments.
    let edited = call(
        &db,
        &a,
        "update_todo",
        json!({
            "project_id": "Album",
            "id": created["id"],
            "version": 1,
            "title": "  新标题  ",
            "due": "2027-01-15"
        }),
    )["todo"]
        .clone();
    assert_eq!(edited["version"], 2);
    assert_eq!(edited["status"], "open");
    assert_eq!(edited["title"], "新标题");
    assert_eq!(edited["due"], "2027-01-15");
    assert_eq!(edited["notes"], "n1");

    // Clear due with explicit null.
    let cleared = call(
        &db,
        &a,
        "update_todo",
        json!({
            "project_id": "Album",
            "id": created["id"],
            "version": 2,
            "due": null
        }),
    )["todo"]
        .clone();
    assert_eq!(cleared["version"], 3);
    assert!(cleared["due"].is_null());

    // Clear due with empty string after setting it again.
    let set_again = call(
        &db,
        &a,
        "update_todo",
        json!({ "project_id": "Album", "id": created["id"], "version": 3, "due": "2027-02-01" }),
    )["todo"]
        .clone();
    assert_eq!(set_again["due"], "2027-02-01");
    let cleared_empty = call(
        &db,
        &a,
        "update_todo",
        json!({ "project_id": "Album", "id": created["id"], "version": 4, "due": "   " }),
    )["todo"]
        .clone();
    assert!(cleared_empty["due"].is_null());
    assert_eq!(cleared_empty["version"], 5);

    // Reject stale version, blank title, invalid status, and no-field update.
    assert!(matches!(
        db.handoff(&a, "update_todo", &json!({ "project_id": "Album", "id": created["id"], "version": 1, "title": "stale" })),
        Err(HandoffError::Conflict)
    ));
    assert!(matches!(
        db.handoff(&a, "update_todo", &json!({ "project_id": "Album", "id": created["id"], "version": 5, "title": "   " })),
        Err(HandoffError::Invalid(_))
    ));
    assert!(matches!(
        db.handoff(&a, "update_todo", &json!({ "project_id": "Album", "id": created["id"], "version": 5, "status": "bogus" })),
        Err(HandoffError::Invalid(_))
    ));
    assert!(matches!(
        db.handoff(&a, "update_todo", &json!({ "project_id": "Album", "id": created["id"], "version": 5 })),
        Err(HandoffError::Invalid(_))
    ));
    // Backward compatibility: status-only update still works.
    let done = call(
        &db,
        &a,
        "update_todo",
        json!({ "project_id": "Album", "id": created["id"], "version": 5, "status": "done" }),
    )["todo"]
        .clone();
    assert_eq!(done["status"], "done");
    assert_eq!(done["version"], 6);
}

#[test]
fn p0_non_project_fail_closed_and_explicit_cross_source_boundary() {
    use memobaton_core::{
        access::{non_project_visibility, ReadPolicy},
        store::FeedQuery,
    };
    let f = Fixture::new();
    let db = f.open();
    let owner = actor(&db, "owner", &["owner"]);
    // Source A starts with project:A (typical Web UI setup) and later removes its last project.
    let src_a_initial = actor(
        &db,
        "source-a",
        &["project:A", "memory:read", "memory:write", "commitments:read"],
    );
    let src_b = actor(&db, "source-b", &["memory:read", "memory:write"]);
    let cross_reader = actor(
        &db,
        "cross-reader",
        &["memory:read", "memory:cross_source"],
    );
    let proj_with_cross = actor(
        &db,
        "proj-cross",
        &["project:A", "memory:read", "memory:cross_source"],
    );
    let rec_tok = actor(&db, "phone-mic", &["transcript:write"]);

    // Insert legacy feed memories & segments under external sources to verify ReadPolicy cannot be bypassed.
    let now = chrono::Utc::now();
    db.insert_memory("mic", "mic", "summary", "MIC_SECRET_MEM", None, now)
        .unwrap();
    db.insert_segment("phone-mic", "device", now, now, None, "PHONE_SECRET_SEG")
        .unwrap();

    // Both sources report non-project turns (omitting project_id) plus a fact each.
    let ma = call(
        &db,
        &src_a_initial,
        "report",
        json!({
            "session_id": "s-a",
            "message_id": "m-a-1",
            "turn": { "source": "original", "user": "SOURCE_A_NON_PROJECT_TURN", "reply": "reply-a" },
            "items": [{ "type": "decision", "topic_key": "requirement:a", "statement": "FACT_FROM_A" }]
        }),
    );
    let mb = call(
        &db,
        &src_b,
        "report",
        json!({
            "session_id": "s-b",
            "message_id": "m-b-1",
            "turn": { "source": "original", "user": "SOURCE_B_NON_PROJECT_TURN", "reply": "reply-b" },
            "items": [{ "type": "decision", "topic_key": "requirement:b", "statement": "FACT_FROM_B" }]
        }),
    );

    // 1. Owner sees both sources across list, get_evidence, recall, query_facts, list_changes, get_handoff, and ReadPolicy.
    assert_eq!(non_project_visibility(&owner), "owner_all");
    let owner_list = call(&db, &owner, "list_agent_conversations", json!({}));
    assert_eq!(owner_list["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(&db, &owner, "get_evidence", json!({ "material_id": ma["material_id"] }))["turn"]["user"],
        "SOURCE_A_NON_PROJECT_TURN"
    );
    assert_eq!(
        call(&db, &owner, "get_evidence", json!({ "material_id": mb["material_id"] }))["turn"]["user"],
        "SOURCE_B_NON_PROJECT_TURN"
    );
    assert_eq!(
        call(&db, &owner, "recall", json!({ "mode": "recent", "limit": 10 }))["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&db, &owner, "query_facts", json!({}))["hits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&db, &owner, "list_changes", json!({}))["changes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let owner_handoff = call(&db, &owner, "get_handoff", json!({}));
    assert_eq!(owner_handoff["recent_turns"].as_array().unwrap().len(), 2);
    assert_eq!(owner_handoff["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(owner_handoff["unorganized_turns"], 2);
    assert_eq!(
        db.query_feed(&ReadPolicy::from_principal(&owner), &FeedQuery { limit: 20, ..Default::default() })
            .unwrap()
            .items
            .len(),
        2
    );

    // Under the 4-category model, legacy `memory:read` maps to `project:read` (`category_all`)
    // covering all project & non-project Agent sessions, while personal voice feed stays empty/denied!
    db.update_token(
        src_a_initial.id,
        Some(vec!["memory:read".into(), "memory:write".into(), "commitments:read".into()]),
        None,
        None,
    )
    .unwrap();
    let src_a = db.principal_by_id(src_a_initial.id).unwrap().unwrap();
    assert_eq!(non_project_visibility(&src_a), "category_all");
    assert_eq!(non_project_visibility(&src_b), "category_all");

    let a_list = call(&db, &src_a, "list_agent_conversations", json!({}));
    assert_eq!(a_list["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(&db, &src_a, "get_evidence", json!({ "material_id": ma["material_id"] }))["turn"]["user"],
        "SOURCE_A_NON_PROJECT_TURN"
    );
    assert_eq!(
        call(&db, &src_a, "get_evidence", json!({ "material_id": mb["material_id"] }))["turn"]["user"],
        "SOURCE_B_NON_PROJECT_TURN"
    );
    let a_policy = ReadPolicy::from_principal(&src_a);
    assert!(!a_policy.can_read_activity);
    assert!(db
        .query_feed(&a_policy, &FeedQuery { limit: 20, ..Default::default() })
        .unwrap()
        .items
        .is_empty());
    // Recording token is upload-only (`transcript:write`) and grants zero read categories.
    let rec_policy = ReadPolicy::from_principal(&rec_tok);
    assert!(!rec_policy.can_read_projects);
    assert!(!rec_policy.can_read_activity);
    assert!(!rec_policy.can_read_profile);
    assert!(!rec_policy.can_read_memories);
    assert!(!rec_policy.can_read_transcripts);

    // 3. Explicit memory:cross_source + memory:read sees both activity feed and Agent sessions.
    assert_eq!(non_project_visibility(&cross_reader), "category_all");
    let cr_list = call(&db, &cross_reader, "list_agent_conversations", json!({}));
    assert_eq!(cr_list["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(&db, &cross_reader, "get_evidence", json!({ "material_id": ma["material_id"] }))["turn"]["user"],
        "SOURCE_A_NON_PROJECT_TURN"
    );
    assert_eq!(
        call(&db, &cross_reader, "get_evidence", json!({ "material_id": mb["material_id"] }))["turn"]["user"],
        "SOURCE_B_NON_PROJECT_TURN"
    );
    assert_eq!(
        call(&db, &cross_reader, "recall", json!({ "mode": "recent", "limit": 10 }))["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&db, &cross_reader, "query_facts", json!({}))["hits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&db, &cross_reader, "get_handoff", json!({}))["recent_turns"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Cross-source memory reads still exclude the raw recording transcript.
    let feed = db.query_feed(&ReadPolicy::from_principal(&cross_reader),
        &FeedQuery { limit: 20, ..Default::default() }).unwrap();
    assert!(matches!(&feed.items[..], [memobaton_core::store::FeedItem::Memory(m)] if m.text == "MIC_SECRET_MEM"));

    // 4. Under the 4-category model, `non_project_visibility` returns `category_all` for project/activity readers;
    // voice feed remains restricted to `allowed_sources` when set.
    db.set_token_sources("cross-reader", Some(vec![format!("agent:{}", src_b.id)]))
        .unwrap();
    let cross_b_only = db.principal_by_id(cross_reader.id).unwrap().unwrap();
    assert_eq!(non_project_visibility(&cross_b_only), "category_all");
    let crb_list = call(&db, &cross_b_only, "list_agent_conversations", json!({}));
    assert_eq!(crb_list["items"].as_array().unwrap().len(), 1);
    assert_eq!(non_project_visibility(&proj_with_cross), "category_all");
    assert_eq!(
        call(&db, &proj_with_cross, "list_agent_conversations", json!({}))["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    db.set_token_sources("source-a", Some(vec![])).unwrap();
    let src_a_empty = db.principal_by_id(src_a.id).unwrap().unwrap();
    assert_eq!(non_project_visibility(&src_a_empty), "category_all");
    assert!(db
        .query_feed(&ReadPolicy::from_principal(&src_a_empty), &FeedQuery { limit: 20, ..Default::default() })
        .unwrap()
        .items
        .is_empty());
    assert_eq!(
        call(&db, &src_a_empty, "recall", json!({ "mode": "recent", "limit": 10 }))["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert!(matches!(
        db.handoff(&src_a_empty, "get_evidence", &json!({ "material_id": ma["material_id"] })),
        Err(HandoffError::Forbidden)
    ));
    assert!(matches!(
        db.handoff(&src_a_empty, "report", &json!({ "turn": { "user": "blocked" } })),
        Err(HandoffError::Forbidden)
    ));

    // 7. Revoked token is denied cleanly.
    db.revoke_token("source-b").unwrap();
    for tool in ["list_agent_conversations", "recall", "get_handoff", "query_facts", "list_changes"] {
        assert!(matches!(
            db.handoff(&src_b, tool, &json!({})),
            Err(HandoffError::Forbidden)
        ));
    }
    assert!(matches!(
        db.handoff(&src_b, "get_evidence", &json!({ "material_id": mb["material_id"] })),
        Err(HandoffError::Forbidden)
    ));
}

#[test]
fn p0_1_removing_last_project_with_allowed_sources_never_escalates() {
    use memobaton_core::{
        access::{non_project_visibility, ReadPolicy},
        store::FeedQuery,
    };
    let f = Fixture::new();
    let db = f.open();
    let _owner = actor(&db, "owner", &["owner"]);
    let b = actor(&db, "source-b", &["memory:read", "memory:write"]);
    let a_tok = generate_uuid_v4();
    db.create_token_with_sources(
        "source-a",
        &a_tok,
        &["project:P1", "memory:read"],
        "test",
        "",
        "",
        Some(vec![format!("agent:{}", b.id)]),
    )
    .unwrap();
    let a_before = db.verify_token(&a_tok).unwrap().unwrap();

    // Seed B's non-project turn plus legacy memory and segment under agent:<B>.
    let _mb = call(
        &db,
        &b,
        "report",
        json!({
            "session_id": "s-b",
            "message_id": "m-b-1",
            "turn": { "source": "original", "user": "B_PRIVATE_NON_PROJECT", "reply": "b-reply" },
            "items": [{ "type": "decision", "topic_key": "requirement:b", "statement": "B_FACT" }]
        }),
    );
    let now = chrono::Utc::now();
    db.insert_memory(
        &format!("agent:{}", b.id),
        "agent",
        "summary",
        "B_LEGACY_MEMORY",
        None,
        now,
    )
    .unwrap();
    db.insert_segment(
        &format!("agent:{}", b.id),
        "agent",
        now,
        now,
        None,
        "B_LEGACY_SEGMENT",
    )
    .unwrap();

    // Under the 4-category model, legacy `memory:read` maps to `project:read` (`category_all`),
    // so Agent sessions are visible, while personal voice memories/segments (`query_feed`) stay strictly hidden!
    assert_eq!(non_project_visibility(&a_before), "category_all");
    assert!(db
        .query_feed(
            &ReadPolicy::from_principal(&a_before),
            &FeedQuery { limit: 20, ..Default::default() }
        )
        .unwrap()
        .items
        .is_empty());

    // Remove project:P1 leaving `memory:read` (`project:read`); voice feed stays empty.
    db.update_token(
        a_before.id,
        Some(vec!["memory:read".into()]),
        None,
        None,
    )
    .unwrap();
    let a_after = db.verify_token(&a_tok).unwrap().unwrap();
    assert_eq!(non_project_visibility(&a_after), "category_all");
    assert!(!ReadPolicy::from_principal(&a_after).can_read_activity);
    assert!(db
        .query_feed(
            &ReadPolicy::from_principal(&a_after),
            &FeedQuery { limit: 20, ..Default::default() }
        )
        .unwrap()
        .items
        .is_empty());
    let rec = call(&db, &a_after, "recall", json!({ "mode": "recent", "limit": 10 }));
    assert!(!rec.to_string().contains("B_LEGACY_MEMORY"));
    assert!(!rec.to_string().contains("B_LEGACY_SEGMENT"));
    let facts = call(&db, &a_after, "query_facts", json!({}));
    assert!(!facts.to_string().contains("B_LEGACY_MEMORY"));
    assert!(!facts.to_string().contains("B_LEGACY_SEGMENT"));
    let changes = call(&db, &a_after, "list_changes", json!({}));
    assert!(!changes.to_string().contains("B_LEGACY_MEMORY"));
    let h = call(&db, &a_after, "get_handoff", json!({}));
    assert!(!h.to_string().contains("B_LEGACY_MEMORY"));
    assert!(!h.to_string().contains("B_LEGACY_SEGMENT"));
    assert!(db
        .query_feed(
            &ReadPolicy::from_principal(&a_after),
            &FeedQuery { limit: 20, ..Default::default() }
        )
        .unwrap()
        .items
        .is_empty());
}

#[test]
fn todo_created_material_id_only_from_v1_and_respects_visibility() {
    let f = Fixture::new();
    let db = f.open();
    const PROJ_RW: &[&str] = &[
        "project:MatVis",
        "memory:read",
        "memory:write",
        "commitments:read",
        "commitments:write",
    ];
    let a = actor(&db, "mat-a", PROJ_RW);
    let b = actor(&db, "mat-b", PROJ_RW);
    let c = actor(&db, "mat-c", PROJ_RW);
    let owner = actor(&db, "mat-owner", &["owner"]);

    let ma = call(
        &db,
        &a,
        "report",
        json!({"project_id": "MatVis", "message_id": "ma", "text": "origin material"}),
    );
    let mb = call(
        &db,
        &b,
        "report",
        json!({"project_id": "MatVis", "message_id": "mb", "text": "result material"}),
    );
    let ma_c = call(
        &db,
        &c,
        "report",
        json!({"project_id": "MatVis", "message_id": "ma-c", "text": "restricted origin"}),
    );
    let mb_c = call(
        &db,
        &c,
        "report",
        json!({"project_id": "MatVis", "message_id": "mb-c", "text": "restricted result"}),
    );

    // Case 1: created without material_id, updated/completed with mb.
    let t1 = call(
        &db,
        &a,
        "create_todo",
        json!({"project_id": "MatVis", "title": "no origin mat", "message_id": "t1-create"}),
    )["todo"]
        .clone();
    call(
        &db,
        &b,
        "update_todo",
        json!({
            "project_id": "MatVis",
            "id": t1["id"],
            "version": t1["version"],
            "status": "done",
            "message_id": "t1-done",
            "material_id": mb["material_id"]
        }),
    );

    // Case 2: created with ma, updated/completed with mb.
    let t2 = call(
        &db,
        &a,
        "create_todo",
        json!({
            "project_id": "MatVis",
            "title": "with origin mat",
            "message_id": "t2-create",
            "material_id": ma["material_id"]
        }),
    )["todo"]
        .clone();
    call(
        &db,
        &b,
        "update_todo",
        json!({
            "project_id": "MatVis",
            "id": t2["id"],
            "version": t2["version"],
            "status": "done",
            "message_id": "t2-done",
            "material_id": mb["material_id"]
        }),
    );

    // Case 3: todo edited by A and B, referencing materials owned by C.
    let t3 = call(
        &db,
        &a,
        "create_todo",
        json!({
            "project_id": "MatVis",
            "title": "restricted refs",
            "message_id": "t3-create",
            "material_id": ma_c["material_id"]
        }),
    )["todo"]
        .clone();
    call(
        &db,
        &b,
        "update_todo",
        json!({
            "project_id": "MatVis",
            "id": t3["id"],
            "version": t3["version"],
            "status": "done",
            "message_id": "t3-done",
            "material_id": mb_c["material_id"]
        }),
    );

    let list_owner = call(&db, &owner, "list_todos", json!({"project_id": "MatVis", "status": "done"}));
    let owner_items = list_owner["items"].as_array().unwrap();
    let h_owner = call(&db, &owner, "get_handoff", json!({"project_id": "MatVis"}));
    let h_owner_done = h_owner["project_shared"]["progress"]["done_todos"]
        .as_array()
        .unwrap();

    for items in [owner_items, h_owner_done] {
        let got1 = items.iter().find(|t| t["id"] == t1["id"]).unwrap();
        assert!(got1["created_material_id"].is_null(), "t1 should have no created_material_id: {got1}");
        assert_eq!(got1["result_material_id"], mb["material_id"]);

        let got2 = items.iter().find(|t| t["id"] == t2["id"]).unwrap();
        assert_eq!(got2["created_material_id"], ma["material_id"]);
        assert_eq!(got2["result_material_id"], mb["material_id"]);

        let got3 = items.iter().find(|t| t["id"] == t3["id"]).unwrap();
        assert_eq!(got3["created_material_id"], ma_c["material_id"]);
        assert_eq!(got3["result_material_id"], mb_c["material_id"]);
    }

    // Viewer restricted to sources A and B can see t3 (edited by A/B), but must NOT see C's material IDs.
    let viewer_tok = generate_uuid_v4();
    db.create_token_with_sources(
        "mat-viewer",
        &viewer_tok,
        &["project:MatVis", "memory:read", "commitments:read"],
        "test",
        "",
        "",
        Some(vec![format!("agent:{}", a.id), format!("agent:{}", b.id)]),
    )
    .unwrap();
    let viewer = db.verify_token(&viewer_tok).unwrap().unwrap();

    let list_viewer = call(&db, &viewer, "list_todos", json!({"project_id": "MatVis", "status": "done"}));
    let viewer_items = list_viewer["items"].as_array().unwrap();
    let h_viewer = call(&db, &viewer, "get_handoff", json!({"project_id": "MatVis"}));
    let h_viewer_done = h_viewer["project_shared"]["progress"]["done_todos"]
        .as_array()
        .unwrap();

    for items in [viewer_items, h_viewer_done] {
        let got3 = items.iter().find(|t| t["id"] == t3["id"]).unwrap();
        assert!(got3["material_id"].is_null(), "t3 material_id must be redacted: {got3}");
        assert!(got3["created_material_id"].is_null(), "t3 created_material_id must be redacted: {got3}");
        assert!(got3["result_material_id"].is_null(), "t3 result_material_id must be redacted: {got3}");

        // Materials owned by A/B remain visible.
        let got2 = items.iter().find(|t| t["id"] == t2["id"]).unwrap();
        assert_eq!(got2["created_material_id"], ma["material_id"]);
        assert_eq!(got2["result_material_id"], mb["material_id"]);
    }
}

#[test]
fn todo_sources_gate_new_agent_tasks_only() {
    use memobaton_core::store::{KV_TODO_AGENT, KV_TODO_VOICE};
    let f = Fixture::new();
    let db = f.open();
    let agent = actor(&db, "agent", RW);
    let owner = actor(&db, "owner", &["owner"]);
    let original = json!({"project_id":"Album","message_id":"old","title":"one"});
    let receipt = call(&db, &agent, "create_todo", original.clone());
    for (i, (allow_agent, voice)) in [(false,false), (true,false), (true,true), (false,true)].into_iter().enumerate() {
        db.set_kv(KV_TODO_AGENT, &allow_agent.to_string()).unwrap();
        db.set_kv(KV_TODO_VOICE, &voice.to_string()).unwrap();
        let args = json!({"project_id":"Album","message_id":format!("new{i}"),"title":"one"});
        assert_eq!(db.handoff(&agent, "create_todo", &args).is_ok(), allow_agent);
        call(&db, &owner, "create_todo", args);
        assert_eq!(call(&db, &agent, "create_todo", original.clone())["duplicate"], true);
    }
    call(&db, &agent, "update_todo", json!({"project_id":"Album","message_id":"update",
        "id":receipt["todo"]["id"],"status":"done","version":1}));
    drop(db);
    assert_eq!(f.open().todo_sources().unwrap(), json!({"agent":false,"voice":true}));
    let other = Fixture::new();
    assert_eq!(other.open().todo_sources().unwrap(), json!({"agent":true,"voice":true}));
}

#[test]
fn auto_resolved_report_enforces_explicit_project_scope() {
    let f = Fixture::new();
    let db = f.open();
    let restricted = actor(&db, "only-alpha", &["project:alpha", "project:read", "project:write"]);
    let unrestricted = actor(&db, "all-proj", &["project:read", "project:write"]);

    // Auto-resolved authorized project succeeds.
    let ok_res = db.handoff(
        &restricted,
        "report",
        &json!({
            "workspace_path": "/work/alpha",
            "session_id": "s-alpha",
            "turn": { "user": "alpha work" }
        }),
    );
    assert!(ok_res.is_ok(), "authorized auto-resolved alpha should succeed: {ok_res:?}");

    // Auto-resolved unauthorized project MUST be rejected before creating project or material.
    let deny_res = db.handoff(
        &restricted,
        "report",
        &json!({
            "workspace_path": "/work/beta",
            "session_id": "s-beta",
            "turn": { "user": "beta work" }
        }),
    );
    assert!(
        matches!(deny_res, Err(HandoffError::Forbidden)),
        "unauthorized auto-resolved beta must be Forbidden: {deny_res:?}"
    );
    let (beta_exists, beta_mats): (bool, i64) = db
        .with_conn(|c| {
            let ex: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id = 'beta')",
                [],
                |r| r.get(0),
            )?;
            let cnt: i64 = c.query_row(
                "SELECT COUNT(*) FROM agent_materials WHERE scope = 'p:beta'",
                [],
                |r| r.get(0),
            )?;
            Ok((ex, cnt))
        })
        .unwrap();
    assert!(!beta_exists, "beta project must not be created by unauthorized report");
    assert_eq!(beta_mats, 0, "beta material must not be written by unauthorized report");

    // Unrestricted actor continues to auto-resolve and create beta normally.
    let all_res = db.handoff(
        &unrestricted,
        "report",
        &json!({
            "workspace_path": "/work/beta",
            "session_id": "s-beta-ok",
            "turn": { "user": "beta allowed" }
        }),
    );
    assert!(all_res.is_ok(), "unrestricted actor should create beta: {all_res:?}");
    let beta_now: bool = db
        .with_conn(|c| {
            c.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id = 'beta')", [], |r| r.get(0))
                .map_err(Into::into)
        })
        .unwrap();
    assert!(beta_now, "unrestricted report should register beta");
}
