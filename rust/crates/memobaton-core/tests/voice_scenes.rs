//! The provider supplies controlled outputs. These test persistence and policy,
//! not spontaneous language model accuracy.
use chrono::{Duration, TimeZone, Utc};
use memobaton_core::{
    access::ReadPolicy,
    llm::MockLlmProvider,
    organizer::OrganizeManager,
    store::{generate_uuid_v4, FeedItem, FeedQuery, Store},
};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn setup() -> (Temp, Arc<Store>, Arc<OrganizeManager>) {
    let t = Temp(std::env::temp_dir().join(generate_uuid_v4()));
    let s = Arc::new(Store::open(&t.0, false).unwrap());
    // Manual runs must not race the default background worker.
    memobaton_core::guided::save_guided_settings(
        &s,
        &memobaton_core::guided::GuidedSettings { auto_organize: false, ..Default::default() },
    ).unwrap();
    let org = Arc::new(OrganizeManager::new(s.clone(), 0));
    (t, s, org)
}
fn add(s: &Store, source: &str, start: i64, text: &str) -> i64 {
    let now = Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 0).unwrap() + Duration::seconds(start);
    s.insert_segment(
        source,
        "device",
        now,
        now + Duration::seconds(4),
        Some("zh"),
        text,
    )
    .unwrap()
}
fn answer(org: &Arc<OrganizeManager>, item: Value) {
    org.set_provider_override(Some(Arc::new(MockLlmProvider::fixed(
        "offline",
        &item.to_string(),
    ))));
}

#[tokio::test]
async fn correction_refreshes_only_exact_interleaved_scene_and_preserves_manual_changes() {
    let (t, s, m) = setup();
    let a = add(&s, "desk", 0, "周一讨论界面方案");
    let b = add(&s, "desk", 4, "家里聚餐安排");
    let c = add(&s, "desk", 8, "决定采用蓝色");
    answer(
        &m,
        json!({"items":[{"summary":"界面采用蓝色","lines":[1,3]},{"summary":"家庭聚餐","lines":[2]}]}),
    );
    assert!(!m.is_worker_running());
    assert_eq!(m.organize_now("manual").await.created_memories, 2);
    let (mem, evidence) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(evidence.iter().map(|r| r.id).collect::<Vec<_>>(), [a, c]);
    assert_eq!(s.get_conversation_context(2).unwrap().unwrap().1[0].id, b);
    let watermark = m.load_watermarks().unwrap();
    s.update_segment_text(c, "决定采用绿色", "owner", "校对")
        .unwrap();
    assert_eq!(m.pending_count(), 2);
    drop(m);
    drop(s);
    let s = Arc::new(Store::open(&t.0, false).unwrap());
    let m = Arc::new(OrganizeManager::new(s.clone(), 0));
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        let input = &msg[1].content;
        assert!(
            input.contains("人工校对")
                && input.contains("绿色")
                && !input.contains("聚餐")
                && !input.contains("蓝色")
        );
        Ok(json!({"summary":"改成绿色","lines":[1,2]}).to_string())
    }))));
    assert!(m.organize_now("manual").await.ok);
    assert_eq!(m.load_watermarks().unwrap(), watermark);
    assert_eq!(
        s.get_conversation_context(mem.id).unwrap().unwrap().0.text,
        "改成绿色"
    );
    let db = rusqlite::Connection::open(&s.db_path).unwrap();
    db.execute(
        "UPDATE memories SET text='手动摘要',edited_at='now' WHERE id=1",
        [],
    )
    .unwrap();
    s.update_segment_text(c, "决定采用红色", "owner", "校对")
        .unwrap();
    assert_eq!(m.pending_count(), 0);
    assert!(!m.reorganize_scene(1).await.ok);
    assert_eq!(
        s.get_conversation_context(1).unwrap().unwrap().0.text,
        "手动摘要"
    );
}

#[tokio::test]
async fn scoped_dedup_precedes_paging_and_never_hides_sole_authorized_capture() {
    let (_t, s, m) = setup();
    for (source, text) in [
        ("desk", "明天下午三点和设计团队开会讨论吊坠的外壳"),
        ("phone", "明天下午三点，和设计团队开会，讨论掉坠的外壳。"),
        ("other", "明天下午三点带猫去做年度体检"),
    ] {
        add(&s, source, 0, text);
    }
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msgs| {
        let t = &msgs[1].content;
        assert!(t.contains("desk") && t.contains("phone") && t.contains("other"));
        Ok(json!({
            "continuation": "none",
            "new_items": [
                {"lines": [1, 3], "title": "设计会议", "summary": "明天下午三点讨论吊坠外壳"},
                {"lines": [2], "title": "年度体检", "summary": "带猫体检"}
            ]
        }).to_string())
    }))));
    assert!(m.organize_now("manual").await.ok);
    let mut policy = ReadPolicy::anonymous_local();
    let mut q = FeedQuery {
        kind: Some("summary".into()),
        limit: 1,
        ..Default::default()
    };
    let first = s.query_feed(&policy, &q).unwrap();
    assert!(first.has_more);
    q.offset = 1;
    let second = s.query_feed(&policy, &q).unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(!second.has_more);
    // Merged multi-source chapter participates in both desk and phone device filters.
    for dev in ["phone", "desk"] {
        let page = s.query_feed_for_device(&policy, &FeedQuery { kind: Some("voice_timeline".into()), limit: 10, ..Default::default() }, None, Some(dev)).unwrap();
        assert_eq!(page.items.len(), 1);
    }
    policy.allowed_sources = Some(vec!["other".into()]);
    q.offset = 0;
    let page = s.query_feed(&policy, &q).unwrap();
    assert!(!page.has_more);
    assert!(matches!(&page.items[..], [FeedItem::Memory(v)] if v.source == "other"));
}

#[tokio::test]
async fn continuation_requires_positive_model_choice_and_reprocess_is_targeted() {
    let (_t, s, m) = setup();
    add(&s, "mic", 0, "会议讨论交付日期");
    answer(&m, json!({"summary":"讨论交付日期"}));
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    add(&s, "mic", 1200, "确认周五交付");
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        assert!(msg[1].content.contains("讨论交付日期"));
        Ok(json!({"continue_previous":true,"summary":"会议确认周五交付"}).to_string())
    }))));
    let out = m.organize_now("manual").await;
    assert!(out.ok, "{:?}", out.error);
    assert_eq!(s.get_conversation_context(1).unwrap().unwrap().1.len(), 2);
    let info = s
        .get_conversation_context(1)
        .unwrap()
        .unwrap()
        .0
        .details
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&info).unwrap()["segment_ids"],
        json!([1, 2])
    );
    add(&s, "phone", 1250, "其他来源的私人内容");
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        assert!(!msg[1].content.contains("私人"));
        Ok(json!({"summary":"重新核对交付"}).to_string())
    }))));
    assert!(m.reorganize_scene(1).await.ok);
    assert!(s.request_voice_rebuild().unwrap() > 0);
    assert!(m.organize_now("rebuild_voice").await.ok);
    assert_eq!(m.pending_count(), 1);
    assert_eq!(
        s.get_conversation_context(1).unwrap().unwrap().0.text,
        "重新核对交付"
    );
}

#[tokio::test]
async fn skipped_line_and_edit_during_inference_do_not_lose_corrections() {
    let (_t, s, m) = setup();
    let id = add(&s, "desk", 0, "嗯");
    answer(&m, json!({"skip":true}));
    assert_eq!(m.organize_now("manual").await.pending, 0);
    s.update_segment_text(id, "周五安排演示", "owner", "补充")
        .unwrap();
    let db = s.clone();
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn(
        "offline",
        move |_| {
            db.update_segment_text(id, "周六安排演示", "owner", "更新")
                .unwrap();
            Ok(json!({"summary":"周五安排演示"}).to_string())
        },
    ))));
    assert!(!m.organize_now("manual").await.ok);
    assert_eq!(m.pending_count(), 1);
    assert_eq!(s.counts().unwrap().memories, 0);
    answer(&m, json!({"summary":"周六安排演示"}));
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    assert_eq!(m.pending_count(), 0);
}

#[tokio::test]
async fn replacing_transcript_preserves_link_and_unrelated_pending_rows() {
    let (_t, s, m) = setup();
    let now = Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 0).unwrap();
    s.commit_recording("mic", "test", "hash", "test.wav", now, &vec![0; 128_000])
        .unwrap();
    let turn = |start_ms, end_ms, text: &str| memobaton_core::asr::AsrUtterance {
        start_ms,
        end_ms,
        text: text.into(),
        language: None,
    };
    let write = |rows: &[_]| {
        s.complete_transcription(
            1,
            1,
            &now.to_rfc3339(),
            &(now + Duration::seconds(4)).to_rfc3339(),
            rows,
        )
    };
    write(&[turn(0, 4000, "原始语音")]).unwrap();
    answer(&m, json!({"summary":"语音摘要"}));
    assert!(m.organize_now("manual").await.ok);
    add(&s, "mic", 90, "另一段");
    let ids = write(&[turn(0, 2000, "重新识别"), turn(2000, 4000, "第二个人")]).unwrap();
    assert_eq!(
        s.get_conversation_context(1)
            .unwrap()
            .unwrap()
            .1
            .iter()
            .map(|v| v.id)
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(m.pending_count(), 3);
    answer(
        &m,
        json!({"items":[{"summary":"第一场","lines":[1]},{"summary":"第二场","lines":[2]}]}),
    );
    assert!(m.reorganize_scene(1).await.ok);
    assert_eq!(m.pending_count(), 1);
    assert!(write(&[turn(0, 4000, "混在一起")]).is_err());
    assert_eq!(
        s.get_conversation_context(1).unwrap().unwrap().1[0].text,
        "重新识别"
    );
}

#[tokio::test]
async fn identical_devices_share_one_draft_and_require_confirmation_but_keep_evidence_and_review_separate_from_tasks() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (temp, s, m) = setup();
    for (name, offset) in [("desk-01", 0), ("phone-02", 1)] {
        let id = add(&s, name, offset, "我周五提交预算表，还要通知财务。");
        add(&s, name, offset + 5, "好，我来发合同。");
        let db = rusqlite::Connection::open(&s.db_path).unwrap();
        db.execute("UPDATE segments SET speaker_label=CASE WHEN id=? THEN '我' ELSE '小王' END WHERE id>=?",[id,id]).unwrap();
        db.execute("DELETE FROM voice_retry", []).unwrap();
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", move |msg| {
        count.fetch_add(1, Ordering::Relaxed);
        assert!(msg[1].content.contains("desk-01") && msg[1].content.contains("phone-02"));
        Ok(json!({
            "summary": "周五提交预算表并通知财务",
            "my_todos": ["周五提交预算表", "通知财务"],
            "my_todo_lines": [1, 1],
            "their_commitments": ["发合同"],
            "their_commitment_lines": [2]
        }).to_string())
    }))));
    let result = m.organize_now("manual").await;
    assert!(result.ok);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let policy = ReadPolicy::anonymous_local();
    let q = FeedQuery {
        kind: Some("conversation".into()),
        limit: 10,
        ..Default::default()
    };
    assert_eq!(s.query_feed(&policy, &q).unwrap().items.len(), 1);
    for dev in ["desk-01", "phone-02"] {
        let page = s.query_feed_for_device(&policy, &FeedQuery { kind: Some("voice_timeline".into()), limit: 10, ..Default::default() }, None, Some(dev)).unwrap();
        assert_eq!(page.items.len(), 1);
    }
    s.insert_token("console", "test-only", &["owner"], "console")
        .unwrap();
    s.insert_token(
        "agent",
        "test-agent",
        &["commitments:read", "commitments:write"],
        "agent",
    )
    .unwrap();
    let owner = s.verify_token("test-only").unwrap().unwrap();
    let agent = s.verify_token("test-agent").unwrap().unwrap();
    let before = s.handoff(&owner, "list_todos", &json!({})).unwrap();
    let db = rusqlite::Connection::open(&s.db_path).unwrap();
    db.execute("INSERT INTO agent_todos(id,version,scope,source,item) VALUES('explicit',1,'u:console','console',?)",
        [json!({"id":"explicit","title":"通知财务","status":"open","created_at":"2026-01-05","updated_at":"2026-01-05"}).to_string()]).unwrap();
    let open = s.handoff(&owner, "list_todos", &json!({})).unwrap();
    assert_eq!(open["suggestions"].as_array().unwrap().len(), 1);
    db.execute("DELETE FROM agent_todos WHERE id='explicit'", [])
        .unwrap();
    drop(db);
    assert_eq!(before["items"], json!([]));
    let suggestions = before["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 2);
    for agent_enabled in ["false", "true"] {
        s.set_kv(memobaton_core::store::KV_TODO_AGENT, agent_enabled).unwrap();
        s.set_kv(memobaton_core::store::KV_TODO_VOICE, "false").unwrap();
        assert_eq!(s.handoff(&owner, "list_todos", &json!({})).unwrap()["suggestions"], json!([]));
        assert!(s.handoff(&owner, "review_voice_todo",
            &json!({"id":suggestions[0]["id"],"action":"confirm"})).is_err());
        s.set_kv(memobaton_core::store::KV_TODO_VOICE, "true").unwrap();
        assert_eq!(s.handoff(&owner, "list_todos", &json!({})).unwrap()["suggestions"], before["suggestions"]);
    }
    assert_eq!(
        s.handoff(&agent, "list_todos", &json!({})).unwrap()["suggestions"],
        json!([])
    );
    for (item, action) in suggestions.iter().zip(["confirm", "ignore"]) {
        let args = json!({"id":item["id"],"action":action});
        assert!(s.handoff(&agent, "review_voice_todo", &args).is_err());
        s.handoff(&owner, "review_voice_todo", &args).unwrap();
        assert!(s.handoff(&owner, "review_voice_todo", &args).is_err());
    }
    // A manual edit breaks the display link, but must not revive the other copy.
    rusqlite::Connection::open(&s.db_path)
        .unwrap()
        .execute(
            "UPDATE memories SET text='已确认',edited_at='now' WHERE id=1",
            [],
        )
        .unwrap();
    drop(m);
    drop(s);
    let s = Store::open(&temp.0, false).unwrap();
    let after = s.handoff(&owner, "list_todos", &json!({})).unwrap();
    assert_eq!(after["suggestions"], json!([]));
    assert_eq!(after["items"].as_array().unwrap().len(), 1);
    assert_eq!(after["items"][0]["title"], suggestions[0]["title"]);
}

async fn reviewed_scene() -> (
    Temp,
    Arc<Store>,
    Arc<OrganizeManager>,
    memobaton_core::store::Principal,
    i64,
) {
    let (temp, s, m) = setup();
    let sid = add(&s, "desk", 0, "我周五提交预算表，还要通知财务。");
    add(&s, "desk", 5, "我来发合同。");
    let db = rusqlite::Connection::open(&s.db_path).unwrap();
    db.execute(
        "UPDATE segments SET speaker_label=CASE WHEN id=? THEN '我' ELSE '小王' END",
        [sid],
    )
    .unwrap();
    db.execute("DELETE FROM voice_retry", []).unwrap();
    db.execute("INSERT INTO audio(source_id,path,started_at,duration_s) SELECT source_id,'test.wav',datetime(started_at,'-3 seconds'),10 FROM segments WHERE id=?",[sid]).unwrap();
    std::fs::create_dir_all(&s.audio_dir).unwrap();
    std::fs::write(s.audio_dir.join("test.wav"), b"private sample").unwrap();
    db.execute("UPDATE segments SET audio_id=1 WHERE id=?", [sid])
        .unwrap();
    answer(
        &m,
        json!({"title":"周五提交","summary":"周五提交预算表并通知财务","decisions":["周五交表"],"my_todos":["周五提交预算表","通知财务"],"my_todo_lines":[1,1],"their_commitments":["发合同"],"their_commitment_lines":[2]}),
    );
    assert!(m.organize_now("manual").await.ok);
    s.insert_token("console", "key", &["owner"], "console")
        .unwrap();
    let owner = s.verify_token("key").unwrap().unwrap();
    (temp, s, m, owner, sid)
}

#[tokio::test]
async fn body_correction_retires_echoed_model_lists_and_keeps_manual_items() {
    let (_temp, s, m, owner, sid) = reviewed_scene().await;
    let list = || s.handoff(&owner, "list_todos", &json!({})).unwrap();
    let old = list()["suggestions"][0].clone();
    assert_eq!(old["has_audio"], true);
    assert_eq!(old["start_seconds"], 3.0);
    assert_eq!(old["speaker_label"], "我");
    let rev=s.handoff(&owner,"update_memory",&json!({"memory_id":"m:1","reason":"更正","version":0,
        "text":"预算表已取消","my_todos":["周五提交预算表","通知财务"],"decisions":["人工核准"],"their_commitments":["发合同"]})).unwrap();
    let d = &rev["current"]["details"];
    assert_eq!(d["inferences_invalidated"], true);
    assert_eq!(d["decisions"], json!(["人工核准"]));
    for k in [
        "my_todos",
        "my_todo_evidence",
        "their_commitments",
        "polished_transcript",
    ] {
        assert!(d.get(k).is_none(), "{d}");
    }
    assert_eq!(list()["suggestions"], json!([]));
    assert!(s
        .handoff(
            &owner,
            "review_voice_todo",
            &json!({"id":old["id"],"action":"confirm"})
        )
        .is_err());
    s.update_segment_text(sid, "我不再提交了", "owner", "校对")
        .unwrap();
    assert_eq!(m.pending_count(), 0);
    let history = s
        .handoff(&owner, "memory_history", &json!({"memory_id":"m:1"}))
        .unwrap();
    assert_eq!(history["current"]["text"], "预算表已取消");
    assert_eq!(
        history["current"]["details"]["decisions"],
        json!(["人工核准"])
    );
    let items = s.handoff(&owner, "list_commitments", &json!({})).unwrap();
    assert_eq!(items["items"].as_array().unwrap().len(), 1);
    let reverted=s.handoff(&owner,"revert_memory",&json!({"memory_id":"m:1","version":history["version"],"confirm":true,"edit_id":rev["version"]})).unwrap();
    assert!(reverted["current"]["details"]["my_todos"].is_null());
    assert_eq!(list()["suggestions"], json!([]));
}

#[tokio::test]
async fn project_confirmation_is_title_only_and_correction_preserves_task() {
    let (_temp, s, m, owner, sid) = reviewed_scene().await;
    for name in ["a", "b"] {
        s.insert_token(
            name,
            name,
            &[
                "memory:read",
                "commitments:read",
                "commitments:write",
                &format!("project:{name}"),
            ],
            "agent",
        )
        .unwrap();
        s.handoff(
            &owner,
            "create_todo",
            &json!({"project_id":name,"title":"原有事项"}),
        )
        .unwrap();
    }
    let a = s.verify_token("a").unwrap().unwrap();
    let b = s.verify_token("b").unwrap().unwrap();
    let list =
        |p: &memobaton_core::store::Principal| s.handoff(p, "list_todos", &json!({})).unwrap();
    let drafts = list(&owner)["suggestions"].clone();
    assert_eq!(list(&a)["suggestions"], json!([]));
    let mut args =
        json!({"id":drafts[0]["id"],"action":"confirm","title":"仅分享此标题","project":"a"});
    assert!(s.handoff(&owner, "review_voice_todo", &args).is_err());
    args.as_object_mut().unwrap().remove("project");
    args["project_id"] = json!("unknown");
    assert!(s.handoff(&owner, "review_voice_todo", &args).is_err());
    args["project_id"] = json!("a");
    assert!(s.handoff(&a, "review_voice_todo", &args).is_err());
    let saved = s.handoff(&owner, "review_voice_todo", &args).unwrap();
    assert_eq!(saved["project_id"], "a");
    assert!(s.handoff(&owner, "review_voice_todo", &args).is_err());
    let shared = list(&a).to_string();
    assert!(shared.contains("仅分享此标题"));
    for private in [
        "预算",
        "通知",
        "desk",
        "quote",
        "memory_id",
        "audio_id",
        "segment_id",
        "material_id",
        "test.wav",
    ] {
        assert!(!shared.contains(private), "{shared}");
    }
    assert!(!list(&b).to_string().contains("仅分享此标题"));
    // Under the 4-category model, `b` was created with `commitments:read` and can read todos (but NOT voice drafts/suggestions).
    assert_eq!(list(&b)["suggestions"], json!([]));
    assert!(list(&b)["items"].as_array().unwrap().len() >= 1);
    for id in ["m:1", "s:1", "1", saved["todo_id"].as_str().unwrap()] {
        assert!(s
            .handoff(
                &a,
                "get_evidence",
                &json!({"project_id":"a","material_id":id})
            )
            .is_err());
    }
    s.update_segment_text(sid, "我已取消预算表", "owner", "校对")
        .unwrap();
    assert_eq!(list(&owner)["suggestions"], json!([]));
    let history = s
        .handoff(&owner, "memory_history", &json!({"memory_id":"m:1"}))
        .unwrap();
    assert!(!history["current"].to_string().contains("周五"));
    assert_eq!(history["current"]["details"]["transcript_changed"], true);
    assert_eq!(
        s.handoff(&owner, "list_commitments", &json!({})).unwrap()["items"],
        json!([])
    );
    assert!(!list(&a).to_string().contains("voice_review_required"));
    assert!(list(&owner).to_string().contains("voice_review_required"));
    answer(&m, json!({"summary":"取消预算表","lines":[1,2]}));
    assert!(m.organize_now("manual").await.ok);
    let items = list(&owner);
    let task = items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == saved["todo_id"])
        .unwrap();
    assert_eq!(task["voice_review_required"], true);
    assert_eq!(task["title"], "仅分享此标题");
    s.handoff(
        &owner,
        "update_todo",
        &json!({"project_id":"a","id":task["id"],"version":task["version"],"title":"已核对"}),
    )
    .unwrap();
    assert!(!list(&owner).to_string().contains("voice_review_required"));
    assert_eq!(
        std::fs::read(s.audio_dir.join("test.wav")).unwrap(),
        b"private sample"
    );
}

#[tokio::test]
async fn pending_overlap_survives_organization_without_becoming_a_commitment() {
    let (_temp, s, m) = setup();
    let me = add(&s, "desk", 0, "这个计划需要再讨论。");
    let other = add(&s, "desk", 5, "我也没有决定。");
    let mixed = add(&s, "desk", 10, "我明天付款。");
    let db = rusqlite::Connection::open(&s.db_path).unwrap();
    db.execute(
        "UPDATE segments SET speaker_label=CASE id WHEN ? THEN '我' WHEN ? THEN '小王' ELSE '说话人待确认（重叠）' END",
        [me, other],
    ).unwrap();
    db.execute("DELETE FROM voice_retry", []).unwrap();
    answer(
        &m,
        json!({"summary":"付款责任待核对","my_todos":["付款"],"my_todo_lines":[3],
            "their_commitments":["付款"],"their_commitment_lines":[3],
            "decisions":["明天付款"],"next":["付款"]}),
    );
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    let (memory, evidence) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(memory.kind, "conversation");
    assert!(evidence
        .iter()
        .any(|r| r.id == mixed && r.text == "我明天付款。"));
    s.insert_token("console", "key", &["owner"], "console")
        .unwrap();
    let owner = s.verify_token("key").unwrap().unwrap();
    let todos = s.handoff(&owner, "list_todos", &json!({})).unwrap();
    assert_eq!(todos["items"], json!([]));
    assert_eq!(todos["suggestions"], json!([]));
    let commitments = s.handoff(&owner, "list_commitments", &json!({})).unwrap();
    assert_eq!(commitments["items"], json!([]));
}

#[tokio::test]
async fn only_explicit_review_of_latest_transcript_clears_manual_scene_warning() {
    use memobaton_core::handoff::HandoffError;
    let (_temp, s, m, owner, sid) = reviewed_scene().await;
    let history = || {
        s.handoff(&owner, "memory_history", &json!({"memory_id":"m:1"}))
            .unwrap()
    };
    let tasks = || s.handoff(&owner, "list_todos", &json!({})).unwrap();
    let draft = tasks()["suggestions"][0].clone();
    s.handoff(
        &owner,
        "review_voice_todo",
        &json!({"id":draft["id"],"action":"confirm"}),
    )
    .unwrap();
    s.handoff(&owner,"update_memory",&json!({"memory_id":"m:1","reason":"人工整理","version":0,"text":"人工正文","decisions":["人工决定"]})).unwrap();
    s.update_segment_text(sid, "首次校对", "owner", "校对")
        .unwrap();
    let first = history();
    let review = |version: &Value| {
        s.handoff(&owner,"update_memory",&json!({"memory_id":"m:1","version":version,"text":"人工正文","reason":"已核对当前转写","reviewed_transcript":true}))
    };
    s.update_segment_text(sid, "再次校对", "owner", "校对")
        .unwrap();
    assert!(matches!(
        review(&first["version"]),
        Err(HandoffError::Conflict)
    ));
    let second = history();
    let title=s.handoff(&owner,"update_memory",&json!({"memory_id":"m:1","version":second["version"],"title":"另一个窗口","reason":"改标题"})).unwrap();
    assert_eq!(title["current"]["details"]["transcript_changed"], true);
    assert!(matches!(
        review(&second["version"]),
        Err(HandoffError::Conflict)
    ));
    let reverted=s.handoff(&owner,"revert_memory",&json!({"memory_id":"m:1","version":title["version"],"edit_id":first["version"],"confirm":true,"reviewed_transcript":true})).unwrap();
    assert_eq!(reverted["current"]["details"]["transcript_changed"], true);
    let checked = review(&reverted["version"]).unwrap();
    assert_eq!(checked["current"]["text"], "人工正文");
    assert_eq!(
        checked["current"]["details"]["decisions"],
        json!(["人工决定"])
    );
    for key in [
        "transcript_changed",
        "inferences_invalidated",
        "my_todo_evidence",
    ] {
        assert!(history()["current"]["details"].get(key).is_none());
    }
    assert_eq!(tasks()["items"][0]["title"], draft["title"]);
    assert_eq!(tasks()["items"][0]["voice_review_required"], true);
    assert_eq!(m.pending_count(), 0);
    s.update_segment_text(sid, "新一轮校对", "owner", "校对")
        .unwrap();
    assert_eq!(history()["current"]["details"]["transcript_changed"], true);
}

fn clip(s: &Store, source: &str, offset: i64, text: &str) -> (i64, Vec<i64>) {
    let start = Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 0).unwrap() + Duration::seconds(offset);
    let key = format!("{source}-{offset}");
    s.commit_recording(
        source,
        &key,
        &key,
        &format!("{key}.wav"),
        start,
        &vec![0; 128_000],
    )
    .unwrap();
    let audio = s
        .recording_receipt_state(source, &key)
        .unwrap()
        .unwrap()
        .audio_id
        .unwrap();
    let rec = s.get_recording(audio).unwrap().unwrap();
    let ids = s
        .commit_recognition(
            audio,
            rec.source_id,
            &rec.started_at,
            &(start + Duration::seconds(4)).to_rfc3339(),
            &[memobaton_core::asr::AsrUtterance {
                start_ms: 0,
                end_ms: 4000,
                text: text.into(),
                language: None,
            }],
            &[Some(if offset == 8 { "小王" } else { "我" }.into())],
            false,
            true,
        )
        .unwrap();
    (audio, ids)
}

async fn gap_scene() -> (
    Temp,
    Arc<Store>,
    Arc<OrganizeManager>,
    memobaton_core::store::Principal,
) {
    let (t, s, m) = setup();
    clip(&s, "desk", 0, "我周五提交预算表");
    clip(&s, "desk", 8, "我收到消息了");
    answer(
        &m,
        json!({"summary":"周五交表","decisions":["周五交表"],"my_todos":["周五提交预算表"],"my_todo_lines":[1]}),
    );
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    s.insert_token("console", "key", &["owner"], "console")
        .unwrap();
    let owner = s.verify_token("key").unwrap().unwrap();
    (t, s, m, owner)
}

#[tokio::test]
async fn late_negation_reopens_one_scene_in_event_order_without_replaying_it() {
    let (_t, s, m, owner) = gap_scene().await;
    let history = || {
        s.handoff(&owner, "memory_history", &json!({"memory_id":"m:1"}))
            .unwrap()
    };
    let list = || s.handoff(&owner, "list_todos", &json!({})).unwrap();
    let draft = list()["suggestions"][0].clone();
    assert_eq!(draft["title"], "周五提交预算表");
    let (audio, ids) = clip(&s, "desk", 4, "不对，取消周五，改到周一");
    assert_eq!(m.pending_count(), 1);
    let before = history();
    assert!(clip(&s, "desk", 4, "不对，取消周五，改到周一").1.is_empty());
    assert_eq!(history(), before);
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        let input = &msg[1].content;
        assert!(input.contains("周五交表") && input.contains("不对，取消周五"));
        Ok(
            json!({"continue_previous":true,"summary":"改到周一","decisions":["周一交表"],"my_todos":[]})
                .to_string(),
        )
    }))));
    assert!(m.organize_now("manual").await.ok);
    let pending = history();
    assert_ne!(pending["version"], before["version"]);
    assert_eq!(
        pending["current"]["details"]["segment_ids"],
        json!([1, ids[0], 2])
    );
    assert_eq!(pending["current"]["text"], "改到周一");
    assert_eq!(list()["suggestions"], json!([]));
    assert!(s
        .handoff(
            &owner,
            "review_voice_todo",
            &json!({"action":"confirm","id":draft["id"]})
        )
        .is_err());
    let rec = s.get_recording(audio).unwrap().unwrap();
    let replay = s
        .commit_recognition(
            audio,
            rec.source_id,
            &rec.started_at,
            "",
            &[memobaton_core::asr::AsrUtterance {
                start_ms: 0,
                end_ms: 4000,
                text: "不对，取消周五，改到周一".into(),
                language: None,
            }],
            &[Some("我".into())],
            false,
            false,
        )
        .unwrap();
    assert_eq!(replay, ids);
    assert_eq!(history()["version"], pending["version"]);
    assert_eq!(history()["current"]["text"], "改到周一");
    assert_eq!(m.pending_count(), 0);
    assert_eq!(s.counts().unwrap().memories, 1);
}

#[tokio::test]
async fn late_evidence_preserves_manual_scene_and_confirmed_task_with_separate_reviews() {
    let (_t, s, m, owner) = gap_scene().await;
    let list = || s.handoff(&owner, "list_todos", &json!({})).unwrap();
    let draft = list()["suggestions"][0].clone();
    s.handoff(
        &owner,
        "review_voice_todo",
        &json!({"action":"confirm","id":draft["id"],"title":"核准的事项"}),
    )
    .unwrap();
    let rev=s.handoff(&owner,"update_memory",&json!({"memory_id":"m:1","version":0,"text":"人工正文","decisions":["人工决定"],"reason":"核对"})).unwrap();
    s.handoff(
        &owner,
        "update_todo",
        &json!({"id":list()["items"][0]["id"],"version":1,"title":"核准的事项"}),
    )
    .unwrap();
    assert!(list()["items"][0]["voice_review_required"].is_null());
    clip(&s, "desk", 4, "不要交表了");
    let history = s
        .handoff(&owner, "memory_history", &json!({"memory_id":"m:1"}))
        .unwrap();
    assert_eq!(history["version"], rev["version"]);
    assert_eq!(history["current"]["text"], "人工正文");
    assert_eq!(
        history["current"]["details"]["decisions"],
        json!(["人工决定"])
    );
    assert_eq!(s.get_conversation_context(1).unwrap().unwrap().1.len(), 2);
    assert_eq!(m.pending_count(), 1);
    // Stage B allows continuing a manually edited chapter while protecting manual fields.
    answer(&m, json!({"continue_previous":true,"summary":"不可覆盖","decisions":["模型决定"]}));
    assert!(m.organize_now("manual").await.ok);
    let (mem_after, ev_after) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(mem_after.text, "人工正文");
    let d_after: Value = serde_json::from_str(mem_after.details.as_deref().unwrap()).unwrap();
    assert_eq!(d_after["decisions"], json!(["人工决定"]));
    assert_eq!(ev_after.len(), 3);
    assert!(!m.reorganize_scene(1).await.ok);
    let tasks = list();
    assert_eq!(tasks["items"][0]["title"], "核准的事项");
    assert!(tasks["items"][0]["voice_review_required"].is_null());
    assert_eq!(tasks["items"][0]["version"], 2);
    assert_eq!(tasks["suggestions"], json!([]));
    assert_eq!(s.counts().unwrap().memories, 1);
}

#[tokio::test]
async fn adjacent_other_source_and_deleted_scenes_never_absorb_late_audio() {
    let (_t, s, m, owner) = gap_scene().await;
    clip(&s, "phone", 4, "另一设备的私人内容");
    clip(&s, "desk", 12, "恰好相邻");
    clip(&s, "desk", -4, "恰好相邻的前一片");
    let (mem, rows) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(mem.text, "周五交表");
    assert_eq!(rows.len(), 2);
    assert_eq!(m.pending_count(), 3);
    s.handoff(&owner, "delete_memory", &json!({"memory_id":"m:1"}))
        .unwrap();
    clip(&s, "desk", 4, "删除后独立的新片");
    assert_eq!(m.pending_count(), 4);
    assert!(s.get_conversation_context(1).unwrap().is_none());
    s.with_conn(|db| {
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM voice_evidence WHERE memory_id=1",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM memory_edits WHERE memory_id=1",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn deleted_audio_worker_cannot_steal_a_reused_id_or_invalidate_the_scene() {
    let (_t, s, m, _owner) = gap_scene().await;
    let at = Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 4).unwrap();
    let pcm = vec![0; 128_000];
    s.commit_recording("desk", "gone", "digest", "gone.wav", at, &pcm)
        .unwrap();
    let old = s.next_pending_transcription().unwrap().unwrap();
    s.delete_recording_with_segments(old.audio_id).unwrap();
    s.commit_recording(
        "desk",
        "other",
        "new",
        "new.wav",
        at + Duration::hours(1),
        &pcm,
    )
    .unwrap();
    let new = s.next_pending_transcription().unwrap().unwrap();
    assert_eq!(old.audio_id, new.audio_id);
    let stale = s
        .commit_recognition(
            old.audio_id,
            old.source_id,
            &old.started_at,
            &old.ended_at,
            &[memobaton_core::asr::AsrUtterance {
                start_ms: 0,
                end_ms: 4000,
                text: "已删除的片段".into(),
                language: None,
            }],
            &[],
            false,
            true,
        )
        .unwrap();
    assert!(stale.is_empty());
    assert_eq!(
        s.next_pending_transcription().unwrap().unwrap().started_at,
        new.started_at
    );
    assert_eq!(m.pending_count(), 0);
    assert_eq!(
        s.get_conversation_context(1).unwrap().unwrap().0.text,
        "周五交表"
    );
}

async fn two_scenes() -> (
    Temp,
    Arc<Store>,
    Arc<OrganizeManager>,
    memobaton_core::store::Principal,
) {
    let (t, s, m) = setup();
    clip(&s, "desk", 0, "我周五提交预算表");
    clip(&s, "desk", 4, "我周六发布方案");
    answer(
        &m,
        json!({"items":[{"lines":[1],"summary":"周五交表","decisions":["周五"]},{"lines":[2],"summary":"周六发布","decisions":["周六"]}]}),
    );
    assert_eq!(m.organize_now("manual").await.created_memories, 2);
    s.insert_token("console", "key", &["owner"], "console")
        .unwrap();
    let owner = s.verify_token("key").unwrap().unwrap();
    (t, s, m, owner)
}

#[tokio::test]
async fn ambiguous_selection_and_missing_model_leave_originals_pending_without_review() {
    let (_t, s, m, _) = two_scenes().await;
    let (_, ids) = clip(&s, "desk", 2, "这两项安排全部取消");
    m.set_env_llm_config(None);
    m.set_provider_override(None);
    assert!(!m.organize_now("manual").await.ok);
    for reply in [
        json!({"continue_previous":true,"summary":""}),
    ] {
        answer(&m, reply);
        assert!(!m.organize_now("manual").await.ok);
        assert_eq!(m.pending_count(), 1);
    }
    assert_eq!(
        s.get_segment_by_id(ids[0]).unwrap().unwrap().text,
        "这两项安排全部取消"
    );
    for (id, text) in [(1, "周五交表"), (2, "周六发布")] {
        let (mem, rows) = s.get_conversation_context(id).unwrap().unwrap();
        assert_eq!(mem.text, text);
        assert_eq!(rows.len(), 1);
    }
}

#[tokio::test]
async fn earlier_synonyms_merge_only_by_model_choice_and_keep_time_order() {
    for gap in [0, 1, 37] {
        let (_t, s, m) = setup();
        clip(&s, "desk", 4 + gap, "那就下礼拜一再交吧");
        answer(&m, json!({"summary":"改到下周一"}));
        assert!(m.organize_now("manual").await.ok);
        let (_, ids) = clip(&s, "desk", 0, "我周五递送预算表");
        assert_eq!(s.get_conversation_context(1).unwrap().unwrap().1.len(), 1);
        m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
            assert!(msg[1].content.contains("改到下周一"));
            Ok(json!({"summary":"预算表下周一交","continue_previous":true}).to_string())
        }))));
        assert!(m.organize_now("manual").await.ok);
        let (mem, rows) = s.get_conversation_context(1).unwrap().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, ids[0]);
        assert_eq!(mem.covers_from.as_ref(), Some(&rows[0].started_at));
        assert_eq!(mem.covers_to.as_ref(), Some(&rows[1].ended_at));
        assert_eq!(m.pending_count(), 0);
    }
}

#[tokio::test]
async fn confirmed_task_is_preserved_on_model_revision() {
    let (_t, s, m, owner) = gap_scene().await;
    let list = || s.handoff(&owner, "list_todos", &json!({})).unwrap();
    let draft = list()["suggestions"][0].clone();
    s.handoff(
        &owner,
        "review_voice_todo",
        &json!({"action":"confirm","id":draft["id"]}),
    )
    .unwrap();
    clip(&s, "desk", 4, "先别送了");
    answer(&m, json!({"continue_previous":true,"summary":"暂缓交表","my_todos":[]}));
    assert!(m.organize_now("manual").await.ok);
    assert_eq!(list()["items"][0]["voice_review_required"], true);
    assert_eq!(list()["items"][0]["title"], draft["title"]);
}

#[tokio::test]
async fn deleted_late_scene_drops_retry_and_only_explicit_restore_requeues() {
    let (_t, s, m, owner) = gap_scene().await;
    clip(&s, "desk", 4, "不要交表了");
    answer(&m, json!({"continue_previous":true,"summary":"取消"}));
    assert!(m.organize_now("manual").await.ok);
    s.update_segment_text(1, "校对原句", "owner", "校对")
        .unwrap();
    assert_eq!(m.pending_count(), 3);
    s.handoff(&owner, "delete_memory", &json!({"memory_id":"m:1"}))
        .unwrap();
    assert_eq!(m.pending_count(), 0);
    assert!(clip(&s, "desk", 4, "不要交表了").1.is_empty());
    assert!(s.get_conversation_context(1).unwrap().is_none());
    s.handoff(&owner, "restore_memory", &json!({"memory_id":"m:1"}))
        .unwrap();
    assert_eq!(m.pending_count(), 3);
}

#[tokio::test]
async fn speech_adjacency_without_contiguous_audio_does_not_change_a_scene() {
    let (_t, s, m) = setup();
    clip(&s, "desk", 4, "不对，预算表改到周一提交");
    answer(&m, json!({"summary":"原场景"}));
    assert!(m.organize_now("manual").await.ok);
    let at = Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 0).unwrap();
    s.commit_recording("desk", "long", "digest", "long.wav", at, &vec![0; 320000])
        .unwrap();
    let rec = s.next_pending_transcription().unwrap().unwrap();
    s.commit_recognition(
        rec.audio_id,
        rec.source_id,
        &rec.started_at,
        &rec.ended_at,
        &[memobaton_core::asr::AsrUtterance {
            start_ms: 0,
            end_ms: 4000,
            text: "我周五提交预算表".into(),
            language: None,
        }],
        &[],
        false,
        true,
    )
    .unwrap();
    let (mem, rows) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(mem.text, "原场景");
    assert_eq!(rows.len(), 1);
    assert_eq!(m.pending_count(), 1);
}

#[tokio::test]
async fn concurrent_manual_edit_fences_model_continuation() {
    let (_t, s, m, owner) = gap_scene().await;
    clip(&s, "desk", 4, "暂停");
    let incoming = s.clone();
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn(
        "offline",
        move |_| {
            incoming
                .handoff(
                    &owner,
                    "update_memory",
                    &json!({"memory_id":"m:1","version":0,"text":"人工修改","reason":"核对"}),
                )
                .unwrap();
            Ok(json!({"summary":"过期推断","continue_previous":true}).to_string())
        },
    ))));
    assert!(!m.organize_now("manual").await.ok);
    let (mem, rows) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(mem.text, "人工修改");
    assert_eq!(rows.len(), 2);
    assert_eq!(m.pending_count(), 1);
}

#[tokio::test]
async fn time_overlap_and_correction_words_do_not_overrule_independence() {
    for offset in [0, 2, 4] {
        let (_t, s, m) = setup();
        clip(&s, "desk", 4, "不对，明天上午提交预算表");
        answer(&m, json!({"summary":"预算表"}));
        assert!(m.organize_now("manual").await.ok);
        clip(&s, "desk", offset - 1, "明天上午带孩子去看牙");
        answer(&m, json!({"summary":"看牙","continue_previous":false}));
        assert_eq!(m.organize_now("manual").await.created_memories, 1);
        assert_eq!(
            s.get_conversation_context(1).unwrap().unwrap().0.text,
            "预算表"
        );
        assert_eq!(s.get_conversation_context(2).unwrap().unwrap().1.len(), 1);
    }
}

#[tokio::test]
async fn restart_after_sixty_resumes_at_61_and_compares_backfill_before_or_after_drain() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for during in [true, false] {
        let (tmp, s, m) = setup();
        m.set_batch_limits(12, 100_000);
        for i in 1..=181 {
            add(&s, "desk", i * 10, &format!("第{i}段原文"));
        }
        s.update_segment_text(91, "校正第91段原文", "owner", "校对")
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn(
            "offline",
            move |_| {
                let batch = n.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(match batch {
                    1 => json!({"summary":"背景材料"}).to_string(),
                    2..=4 => json!({"summary":"背景材料","continue_previous":true}).to_string(),
                    5 => json!({"summary":"预算周五交"}).to_string(),
                    _ => "invalid private output".to_string(),
                })
            },
        ))));
        let result = m.organize_now("manual").await;
        assert!(!result.ok);
        assert_eq!((result.created_memories, result.pending), (2, 121));
        assert_eq!(calls.load(Ordering::SeqCst), 7);
        assert_eq!(m.load_watermarks().unwrap().values().next(), Some(&60));
        assert_eq!(
            result.status.items[0].detail.as_deref(),
            Some("batch=6 stage=invalid_output")
        );
        drop(m);
        drop(s);
        let s = Arc::new(Store::open(&tmp.0, false).unwrap());
        let m = Arc::new(OrganizeManager::new(s.clone(), 0));
        m.set_batch_limits(12, 100_000);
        assert_eq!(m.pending_count(), 121);
        assert!(!json!(m.status()).to_string().contains("private"));
        let backfill = || {
            let at =
                Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 0).unwrap() + Duration::milliseconds(604765);
            assert_eq!(
                s.insert_segment(
                    "desk",
                    "device",
                    at,
                    at + Duration::seconds(2),
                    Some("zh"),
                    "挪到下周一吧"
                )
                .unwrap(),
                182
            );
        };
        if during {
            backfill();
        }
        let seen = Arc::new(AtomicUsize::new(0));
        let n = seen.clone();
        m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline",move |msg|{
            let input=&msg[1].content;
            let lines:Vec<_>=input.lines().filter(|line|line.starts_with('#')).collect();
            if n.fetch_add(1,Ordering::SeqCst)==0 {
                // Chronological order places the late backfill (604.765s) right before #61 (610s).
                if during {
                    assert!(lines[0].contains("挪到下周一吧") && lines[1].contains("第61段原文"));
                } else {
                    assert!(lines[0].contains("第61段原文"));
                }
            }
            let mut items=vec![];
            for (i,line) in lines.iter().enumerate(){
                if line.contains("挪到下周一吧") {
                    assert!(input.contains("预算周五交"));
                    items.push(json!({"lines":[i+1],"continue_previous":true,"summary":"预算改到周一交"}));
                }
            }
            let remaining:Vec<_>=lines.iter().enumerate().filter(|(_,l)|!l.contains("挪到下周一吧")).map(|(i,_)|i+1).collect();
            if !remaining.is_empty(){items.push(json!({"lines":remaining,"summary":"其他内容"}));}
            Ok(json!({"items":items}).to_string())
        }))));
        let resumed = m.organize_now("manual").await;
        assert!(resumed.ok, "{:?}", resumed.error);
        assert_eq!(resumed.pending, 0);
        if !during {
            assert_eq!(m.load_watermarks().unwrap().values().next(), Some(&181));
            backfill();
            assert!(m.organize_now("manual").await.ok);
        }
        assert_eq!(m.load_watermarks().unwrap().values().next(), Some(&182));
        let (mem, rows) = s.get_conversation_context(2).unwrap().unwrap();
        assert_eq!(mem.text, "预算改到周一交");
        assert_eq!(rows.len(), 13);
        assert_eq!(rows.last().unwrap().id, 182);
        s.with_conn(|db| {
            let totals = db.query_row(
                "SELECT count(*),count(DISTINCT segment_id) FROM voice_evidence",
                [],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )?;
            assert_eq!(totals, (182, 182));
            Ok(())
        })
        .unwrap();
        assert_eq!(m.pending_count(), 0);
        assert!(OrganizeManager::new(s.clone(), 0).status().items.is_empty());
    }
}

#[tokio::test]
async fn late_prerequisite_revises_the_plan_from_actual_excerpts() {
    let (_t, s, m) = setup();
    clip(&s, "desk", 8, "预算周五提交");
    answer(&m, json!({"summary":"周五办理"}));
    assert!(m.organize_now("manual").await.ok);
    clip(&s, "desk", 0, "得先拿到财务的签字");
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        let input = &msg[1].content;
        assert!(input.contains("得先拿到财务的签字") && input.contains("预算周五提交"));
        assert!(!input.contains("segment_ids"));
        Ok(json!({"continue_previous":true,"summary":"财务签字后方可在周五提交预算"}).to_string())
    }))));
    assert!(m.organize_now("manual").await.ok);
    let (mem, rows) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(mem.text, "财务签字后方可在周五提交预算");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text, "得先拿到财务的签字");
}

#[tokio::test]
async fn private_suggestions_are_review_only_and_retire_on_manual_correction() {
    let (_temp, s, m) = setup();
    let sid = add(&s, "desk", 0, "I'm Ada. I'll send teh report.");
    let db = rusqlite::Connection::open(&s.db_path).unwrap();
    db.execute(
        "UPDATE segments SET speaker_label='说话人1' WHERE id=?",
        [sid],
    )
    .unwrap();
    db.execute("DELETE FROM voice_retry", []).unwrap();
    let before = m.load_watermarks().unwrap();
    assert!(!m.organize_now("manual").await.ok);
    assert_eq!(before, m.load_watermarks().unwrap());
    assert_eq!(m.pending_count(), 1);
    answer(
        &m,
        json!({"summary":"Report","interaction":"conversation","people":["Ada"],
        "their_commitments":["Send report"],"their_commitment_lines":[1],
        "my_todos":["Send report"],"my_todo_lines":[1],
        "transcript_corrections":[{"line":1,"before":"teh","after":"the","kind":"minor",
            "confidence":0.98,"reason":"private reason","extra":"rejected"}],
        "speaker_inferences":[{"line":1,"name":"Ada","confidence":0.94,"evidence":"I'm Ada"}]}),
    );
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    let (memory, rows) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(rows[0].text, "I'm Ada. I'll send teh report.");
    assert_eq!(rows[0].speaker_label.as_deref(), Some("说话人1"));
    assert!(!rows[0].speaker_confirmed);
    let d: Value = serde_json::from_str(memory.details.as_deref().unwrap()).unwrap();
    assert_eq!(d["transcript_corrections"][0]["segment_id"], sid);
    assert!(d["transcript_corrections"][0]["extra"].is_null());
    assert_eq!(d["speaker_inferences"][0]["segment_id"], sid);
    assert_eq!(d["people"], json!([]));
    assert!(d["their_commitments"].is_null() && d["my_todos"].is_null());
    for transcripts in [true, false] {
        let mut policy = ReadPolicy::anonymous_local();
        policy.can_read_admin = false;
        policy.can_read_transcripts = transcripts;
        let q = FeedQuery {
            kind: Some("conversation".into()),
            limit: 10,
            ..Default::default()
        };
        let page = s.query_feed(&policy, &q).unwrap();
        let FeedItem::Memory(item) = &page.items[0] else {
            panic!()
        };
        let info = item.details.as_deref().unwrap();
        assert!(!info.contains("Ada") && !info.contains("private reason"));
    }
    add(&s, "desk", 10, "More");
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn(
        "offline",
        |msgs| {
            assert!(!msgs[1].content.contains("private reason"));
            assert!(!msgs[1].content.contains("speaker_inferences"));
            Ok(json!({"summary":"More","continue_previous":true}).to_string())
        },
    ))));
    assert!(m.organize_now("manual").await.ok);
    assert!(s
        .get_conversation_context(1)
        .unwrap()
        .unwrap()
        .0
        .details
        .unwrap()
        .contains("private reason"));
    s.update_segment_text(sid, "Manual correction", "owner", "review")
        .unwrap();
    let (memory, rows) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(rows[0].text, "Manual correction");
    let info = memory.details.unwrap();
    assert!(!info.contains("speaker_inferences") && !info.contains("transcript_corrections"));
}

#[tokio::test]
async fn manual_flush_drains_only_its_source_and_continues_with_context() {
    use memobaton_core::{
        asr::{AsrProvider, MockAsrProvider},
        audio::write_wav_synced,
        store::SaveRecordingOutcome,
        transcription_worker::TranscriptionWorker,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::{sleep, timeout, Duration as Delay};

    let (_tmp, s, m) = setup();
    m.set_settle_secs(3600);
    let clip = |source: &str, n: i64| {
        let id = format!("{n:024x}");
        let name = format!("{id}.wav");
        let mut pcm = [0, 8, 0, 248].repeat(8000);
        // 1s trailing silence ends each utterance cleanly and 4s spacing (2s gap) keeps clips non-contiguous.
        pcm.extend(vec![0u8; 32_000]);
        write_wav_synced(&s.audio_dir.join(&name), &pcm).unwrap();
        let time = Utc.with_ymd_and_hms(2026, 1, 5, 3, 0, 0).unwrap() + Duration::seconds(n * 4);
        let SaveRecordingOutcome::Saved { audio_id } = s
            .commit_recording(source, &id, &id, &name, time, &pcm)
            .unwrap()
        else {
            panic!()
        };
        (id, audio_id)
    };
    let (_, other) = clip("desk", 1);
    let (_, backlog) = clip("phone", 2);
    s.mark_transcription_failure(backlog, "offline").unwrap();
    let (pause, _) = clip("phone", 3);
    s.request_recording_flush("phone", &pause, true).unwrap();
    assert_eq!(
        s.next_pending_transcription().unwrap().unwrap().audio_id,
        backlog
    );
    let (_, resumed) = clip("phone", 4);
    let org = m.clone();
    let asr = Arc::new(MockAsrProvider::new("讨论交付日期"));
    asr.load().unwrap();
    let worker = TranscriptionWorker::spawn_with_callback(
        s.clone(),
        asr,
        Arc::new(|err| assert!(err.is_none(), "{err:?}")),
        Arc::new(move || org.notify_new_segments()),
    );
    let wait = |count| {
        let w = &worker;
        async move {
            timeout(Delay::from_secs(3), async {
                while w.processed_count() < count {
                    sleep(Delay::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    wait(4).await;
    assert_eq!(m.pending_count(), 4); // No configured model retains every transcript.
    assert!(s.next_pending_transcription().unwrap().is_none());
    let rows = s.list_segments(10, 0, None).unwrap().0;
    assert!(rows.iter().any(|r| r.audio_id == Some(other)));
    let corrected = rows
        .iter()
        .find(|r| r.audio_id == Some(backlog))
        .unwrap()
        .id;
    s.correct_segment(corrected, "人工校对日期", "owner", "校对", None, None)
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    memobaton_core::guided::save_guided_settings(&s, &Default::default()).unwrap();
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn(
        "offline",
        move |msg| {
            let input = &msg[1].content;
            match seen.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    assert!(input.contains("人工校对日期"), "{input}");
                    Ok(json!({"summary":"讨论交付安排"}).to_string())
                }
                1 => {
                    assert!(input.contains("讨论交付安排"), "{input}");
                    Ok(json!({"continue_previous":true,"summary":"确定交付安排"}).to_string())
                }
                _ => panic!("duplicate dispatch"),
            }
        },
    ))));
    let until = |n| {
        let m = m.clone();
        async move {
            timeout(Delay::from_secs(2), async {
                while m.pending_count() != n {
                    sleep(Delay::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    until(2).await;
    assert_eq!(s.get_conversation_context(1).unwrap().unwrap().1.len(), 2);
    s.request_recording_flush("phone", &pause, true).unwrap();
    m.notify_new_segments();
    let (stop, _) = clip("phone", 5);
    for _ in 0..2 {
        s.request_recording_flush("phone", &stop, true).unwrap();
        worker.notify();
        m.notify_new_segments();
    }
    wait(5).await;
    until(1).await;
    let scene = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(scene.1.len(), 4);
    assert!(scene.1.iter().any(|r| r.audio_id == Some(resumed)));
    assert!(scene.1.iter().any(|r| r.text == "人工校对日期"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(worker.processed_count(), 5);
    m.stop();
}

#[tokio::test]
async fn cross_device_late_capture_needs_positive_judgment_and_all_grants() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for decision in ["same", "different", "uncertain", "malformed", "failure"] {
        let (_t, s, m) = setup();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let phone = match decision {
            "different" => "下午去游泳",
            "uncertain" => "好的",
            _ => "蓝盒周四发，交小陈",
        };
        m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", move |msg| {
            let t = &msg[1].content;
            seen.fetch_add(1, Ordering::SeqCst);
            assert!(t.contains("phone") && t.contains("desk"));
            if decision == "failure" {
                return Err(memobaton_core::llm::LlmError::new("offline", "offline"));
            }
            if decision == "malformed" {
                return Ok("broken".into());
            }
            if decision == "same" {
                return Ok(json!({"continuation":"merge","merged":{"lines":[1],"title":"发货","summary":"蓝盒交小陈"}}).to_string());
            }
            Ok(json!({"continuation":"none","new_items":[{"lines":[1],"title":"安排","summary":"独立安排"}]}).to_string())
        }))));
        let (first, ids) = clip(&s, "desk", 0, "蓝盒周四发，货号七");
        let prev_mock = m.resolve_provider().unwrap();
        m.set_provider_override(Some(Arc::new(MockLlmProvider::fixed("seed", &json!({"title":"安排","summary":"当天安排"}).to_string()))));
        assert!(m.organize_now("manual").await.ok);
        m.set_provider_override(Some(prev_mock));
        let (second, _) = clip(&s, "phone", 1, phone);
        let run_res = m.organize_now("manual").await;
        if matches!(decision, "failure" | "malformed") {
            assert!(!run_res.ok);
            continue;
        }
        assert!(run_res.ok);
        assert!(matches!(
            s.commit_recording(
                "phone",
                "phone-1",
                "phone-1",
                "repeat.wav",
                Utc::now(),
                &vec![0; 128000]
            )
            .unwrap(),
            memobaton_core::store::SaveRecordingOutcome::Duplicate
        ));
        assert!(m.organize_now("manual").await.ok);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let mut p = ReadPolicy::anonymous_local();
        let page = |p: &ReadPolicy, kind: &str| {
            s.query_feed(
                p,
                &FeedQuery {
                    kind: Some(kind.into()),
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap()
            .items
        };
        for kind in ["timeline", "voice_timeline"] {
            let items = page(&p, kind);
            assert_eq!(items.len(), if decision == "same" { 1 } else { 2 });
            if decision == "same" {
                let FeedItem::Memory(v) = &items[0] else { panic!() };
                assert_eq!(v.text, "蓝盒交小陈");
                let d: Value = serde_json::from_str(v.details.as_ref().unwrap()).unwrap();
                assert_eq!(d["recordings"].as_array().unwrap().len(), 2);
            }
        }
        let _ = (first, second);
        let srcs = s.memory_sources(&p, &[1]).unwrap();
        assert!(srcs.get(&1).is_some_and(|list| !list.is_empty()));
        p.can_read_transcripts = false;
        assert!(
            matches!(&page(&p,"timeline")[0], FeedItem::Memory(v) if !v.details.as_ref().unwrap().contains("recordings"))
        );
        p.can_read_transcripts = true;
        s.update_segment_text(ids[0], "人工更正", "owner", "核对")
            .unwrap();
    }
}

#[tokio::test]
async fn stop_then_backfill_reuses_authorized_model_and_revocation_unlinks_all() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::time::{sleep, timeout, Duration as Delay};
    let (_t, s, m) = setup();
    m.set_settle_secs(3600);
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    memobaton_core::guided::save_guided_settings(&s, &Default::default()).unwrap();
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", move |msg| {
        let n = seen.fetch_add(1, Ordering::SeqCst);
        let input = &msg[1].content;
        if n == 0 {
            assert!(input.contains("desk"));
            return Ok(json!({"continuation":"none","new_items":[{"lines":[1],"title":"北站","summary":"发往北站"}]}).to_string());
        }
        let summary = if input.contains("七箱") { "北站小陈收七箱" } else { "北站小陈收货" };
        Ok(json!({"continuation":"merge","merged":{"lines":[1],"title":"北站","summary":summary}}).to_string())
    }))));
    let view = |sources: Option<Vec<String>>| {
        let mut p = ReadPolicy::anonymous_local();
        p.allowed_sources = sources;
        s.query_feed(
            &p,
            &FeedQuery {
                kind: Some("voice_timeline".into()),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap()
        .items
    };
    for (source, text) in [
        ("desk", "发往北站"),
        ("phone", "收货人小陈"),
        ("watch", "北站七箱"),
    ] {
        clip(&s, source, 0, text);
        let event = format!("{source}-0");
        assert!(s.request_recording_flush(source, &event, true).unwrap());
        assert!(!s.request_recording_flush(source, &event, true).unwrap());
        m.notify_new_segments();
        timeout(Delay::from_secs(5), async {
            while m.pending_count() > 0 {
                sleep(Delay::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    m.stop();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(s.counts().unwrap().memories, 1);
    assert!(matches!(&view(None)[..], [FeedItem::Memory(v)] if v.text.contains("北站小陈收七箱")));
    let srcs = s.memory_sources(&ReadPolicy::anonymous_local(), &[1]).unwrap();
    assert_eq!(srcs[&1].iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), vec!["desk", "phone", "watch"]);
    s.delete_recording_with_segments(3).unwrap();
    let (_, ev) = s.get_conversation_context(1).unwrap().unwrap();
    assert_eq!(ev.len(), 2);
}

#[tokio::test]
async fn no_provider_and_protected_backfill_keep_each_source_accessible() {
    let (_t, s, m) = setup();
    clip(&s, "desk", 0, "甲方的原话");
    clip(&s, "phone", 0, "乙方的原话");
    let view = || {
        s.query_feed(
            &ReadPolicy::anonymous_local(),
            &FeedQuery {
                kind: Some("voice_timeline".into()),
                limit: 10,
                ..Default::default()
            },
        )
        .unwrap()
        .items
    };
    assert!(!m.organize_now("manual").await.ok);
    assert!(matches!(
        &view()[..],
        [FeedItem::Segment(_), FeedItem::Segment(_)]
    ));
    answer(&m, json!({"items":[{"lines":[1],"summary":"甲方摘要"},{"lines":[2],"summary":"乙方摘要"}]}));
    assert!(m.organize_now("manual").await.ok);
    assert_eq!(view().len(), 2);
    rusqlite::Connection::open(&s.db_path)
        .unwrap()
        .execute(
            "UPDATE memories SET text='人工正文',edited_at='now' WHERE id=1",
            [],
        )
        .unwrap();
    clip(&s, "watch", 0, "第三份原话");
    m.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        assert!(msg[1].content.contains("第三份原话"));
        Ok(json!({"continuation":"none","new_items":[{"summary":"补充"}]}).to_string())
    }))));
    assert!(m.organize_now("manual").await.ok);
    assert_eq!(view().len(), 3);
    assert_eq!(
        s.get_conversation_context(1).unwrap().unwrap().0.text,
        "人工正文"
    );
}

#[tokio::test]
async fn device_participation_filters_after_authorization_before_pagination() {
    let (_t, store, manager) = setup();
    for source in ["local", "本机"] {
        add(&store, source, 0, source);
    }
    manager.set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("offline", |msg| {
        assert!(msg[1].content.contains("local") && msg[1].content.contains("本机"));
        Ok(json!({"continuation":"none","new_items":[{"lines":[1,2],"title":"合卷","summary":"共同摘要"}]}).to_string())
    }))));
    assert!(manager.organize_now("manual").await.ok);
    for n in 1..=54 {
        add(&store, "local", n, "甲");
        add(&store, "本机", n, "乙");
    }
    let mut policy = ReadPolicy::anonymous_local();
    assert_eq!(store.timeline_devices(&policy).unwrap(), ["local", "本机"]);
    for kind in ["timeline", "voice_timeline"] {
        for device in ["本机", "local"] {
            let mut query = FeedQuery {
                kind: Some(kind.into()),
                limit: 50,
                ..Default::default()
            };
            let page = store
                .query_feed_for_device(&policy, &query, None, Some(device))
                .unwrap();
            assert_eq!(page.items.len(), 50);
            query.offset = page.next_offset.unwrap();
            let last = store
                .query_feed_for_device(&policy, &query, None, Some(device))
                .unwrap();
            assert!(!last.has_more);
            assert_eq!(last.items.len(), 5);
            let mut ids = std::collections::HashSet::new();
            for row in page.items.iter().chain(last.items.iter()).take(54) {
                let FeedItem::Segment(seg) = row else {
                    panic!()
                };
                assert_eq!(seg.source, device);
                assert!(ids.insert(seg.id));
            }
            assert!(
                matches!(last.items.last(), Some(FeedItem::Memory(m)) if m.id == 1 && m.text == "共同摘要")
            );
        }
    }
    policy.allowed_sources = Some(vec!["本机".into()]);
    assert_eq!(store.timeline_devices(&policy).unwrap(), ["本机"]);
    let q = FeedQuery {
        kind: Some("timeline".into()),
        limit: 100,
        ..Default::default()
    };
    assert!(store
        .query_feed_for_device(&policy, &q, None, Some("local"))
        .unwrap()
        .items
        .is_empty());
}

#[test]
fn skipped_noise_segments_are_hidden_from_timeline() {
    let dir = std::env::temp_dir().join(format!(
        "memobaton-skip-tl-{}",
        memobaton_core::store::generate_uuid_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(&dir, false).unwrap();
    let now = Utc::now();
    let noise_a = store
        .insert_segment("mic", "device", now, now, Some("en"), "I.")
        .unwrap();
    let noise_b = store
        .insert_segment("mic", "device", now, now, Some("en"), "The.")
        .unwrap();
    let keep = store
        .insert_segment("mic", "device", now, now, Some("zh"), "明天上午十点开会")
        .unwrap();
    store
        .with_conn_mut(|c| {
            c.execute(
                "INSERT INTO segment_revisions(segment_id, revised_text, skipped, group_id, model, updated_at)
                 VALUES (?1, '', 1, '', '', '2026-12-31T00:00:00Z'), (?2, '', 1, '', '', '2026-12-31T00:00:00Z')",
                rusqlite::params![noise_a, noise_b],
            )?;
            Ok(())
        })
        .unwrap();
    let policy = ReadPolicy::anonymous_local();
    let tl = store
        .query_feed(
            &policy,
            &FeedQuery {
                kind: Some("timeline".into()),
                limit: 50,
                ..Default::default()
            },
        )
        .unwrap();
    let ids: Vec<i64> = tl
        .items
        .iter()
        .filter_map(|it| match it {
            FeedItem::Segment(s) => Some(s.id),
            _ => None,
        })
        .collect();
    assert_eq!(ids, vec![keep]);
    // Explicit raw segment query still returns all segments including noise.
    let raw = store
        .query_feed(
            &policy,
            &FeedQuery {
                kind: Some("segment".into()),
                limit: 50,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(raw.items.len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn reused_segment_ids_after_permanent_delete_are_still_organized() {
    let (_t, s, m) = setup();
    let old_seg = add(&s, "phone", 0, "旧录音讨论方案");
    answer(&m, json!({"summary":"旧方案"}));
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    assert_eq!(m.pending_count(), 0);

    // Permanently deleting the memory removes the segment and clamps watermark back to 0.
    s.purge_memory_permanently(1).unwrap().unwrap();
    assert_eq!(m.load_watermarks().unwrap().get("1").copied().unwrap_or(0), 0);

    // Reused segment ID should be picked up and organized normally.
    let reused = add(&s, "phone", 10, "新录音确认周五发版");
    assert_eq!(reused, old_seg);
    assert_eq!(m.pending_count(), 1);
    answer(&m, json!({"summary":"周五发版"}));
    let res = m.organize_now("manual").await;
    assert_eq!(res.created_memories, 1);
    assert_eq!(m.pending_count(), 0);

    // Simulate an already-stale high watermark (like existing device DBs where wm > max(seg.id)).
    s.set_kv(
        memobaton_core::store::KV_ORGANIZER_WATERMARKS,
        r#"{"1":144}"#,
    )
    .unwrap();
    let stale_seg = add(&s, "phone", 20, "补充明天的会议时间");
    assert!(stale_seg < 144);
    assert_eq!(m.pending_count(), 1);
    answer(&m, json!({"summary":"明天会议"}));
    let res2 = m.organize_now("manual").await;
    assert_eq!(res2.created_memories, 1);
    assert_eq!(m.pending_count(), 0);

    // A stale-ID noise segment that LLM skips must persist skipped=1 and drop pending to 0 without looping.
    let noise_seg = add(&s, "phone", 30, "嗯");
    assert!(noise_seg < 144);
    assert_eq!(m.pending_count(), 1);
    answer(&m, json!({"skip":true}));
    let res3 = m.organize_now("manual").await;
    assert!(res3.ok);
    assert_eq!(res3.created_memories, 0);
    assert_eq!(m.pending_count(), 0);
    assert!(s.get_segment_by_id(noise_seg).unwrap().unwrap().skipped);
}
