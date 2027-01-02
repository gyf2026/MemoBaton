use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt;
use memobaton_server::{
    api::{build_router, build_router_with_mobile},
    AppState, ServerConfig,
};
use serde_json::{json, Value};
use tower::ServiceExt;

struct Temp(std::path::PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn setup() -> (Temp, ServerConfig) {
    let t = Temp(std::env::temp_dir().join(memobaton_core::store::generate_uuid_v4()));
    let cfg = ServerConfig {
        data_dir: t.0.join("data"),
        require_token: true,
        ..Default::default()
    };
    (t, cfg)
}
async fn call(r: &Router, token: &str, path: &str, body: Value, status: u16) -> Value {
    let mut request = if body.is_null() {
        Request::get(path)
    } else if path.strip_prefix("/api/admin/tokens/").is_some_and(|id| id.parse::<i64>().is_ok())
        || path.starts_with("/api/segments/")
        || (path.starts_with("/api/memories/m:") && !path.ends_with("/voice-review") && !path.ends_with("/revert"))
        || (path.starts_with("/api/todos/") && path != "/api/todos/suggestions")
    {
        Request::patch(path)
    } else {
        Request::post(path)
    };
    if !token.is_empty() {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let res = r
        .clone()
        .oneshot(
            request
                .header("content-type", "application/json")
                .header("x-memobaton-admin", "1")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), status, "{path}");
    serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap()
}
const PAIR: &str = "/api/admin/pairing-links";
const CLAIM: &str = "/api/pair/claim";
fn claim(link: &Value) -> Value {
    json!({"device_name":"移动浏览器","secret":link["secret"],"expected_instance_id":link["instance_id"],"expected_purpose":"mobile_client"})
}

#[tokio::test]
async fn paired_owner_can_manage_agent_grants_without_delegating_ownership() {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    state.store.insert_token("desk", "desktop", &["owner"], "console").unwrap();
    let r = build_router(state.clone());
    let input = json!({"purpose":"mobile_client","management":true,"base_url":"https://example.test"});
    let link = call(&r, "desktop", PAIR, input.clone(), 200).await;
    let mobile = call(&r, "", CLAIM, claim(&link), 200).await;
    let key = mobile["token"].as_str().unwrap();
    let tokens = "/api/admin/tokens";
    // Ordinary `admin` agent preset is removed (returns 400).
    call(&r, key, tokens, json!({
        "name":"agent-admin", "client":"mobile", "agent_usage":"admin", "scopes":[],
        "via":"pair-link:mobile_client", "management":true, "grants_owner":true
    }), 400).await;
    // Project-scoped agent preset works and cannot manage tokens or pairing links.
    let agent = call(&r, key, tokens, json!({
        "name":"agent", "client":"mobile", "agent_usage":"both", "scopes":[]
    }), 200).await;
    let agent_key = agent["token"].as_str().unwrap();
    call(&r, agent_key, tokens, Value::Null, 403).await;
    call(&r, agent_key, PAIR, input, 403).await;
    let list = call(&r, key, tokens, Value::Null, 200).await;
    let agent = list["tokens"].as_array().unwrap().iter().find(|t| t["name"] == "agent").unwrap();
    let path = format!("{tokens}/{}", agent["id"]);
    call(&r, key, &path, json!({"scopes":["memory:read"]}), 200).await;
    let permissions = "/api/context/get_my_permissions";
    assert_eq!(call(&r, agent_key, permissions, json!({}), 200).await["scopes"], json!(["memory:read"]));
    call(&r, key, "/api/admin/tokens/revoke", json!({"name":"agent"}), 200).await;
    call(&r, agent_key, permissions, json!({}), 401).await;
}

#[tokio::test]
async fn explicit_management_pairing_preserves_scope_and_revisions() {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    let db = &state.store;
    db.insert_token("desk", "desk-key", &["owner"], "console")
        .unwrap();
    db.insert_token("mic", "mic-key", &["transcript:write"], "recorder")
        .unwrap();
    db.insert_memory(
        "laptop",
        "device",
        "summary",
        "desktop-only",
        None,
        chrono::Utc::now(),
    )
    .unwrap();
    let r = build_router(state.clone());
    let input = json!({"purpose":"mobile_client","management":true,"base_url":"https://example.test/edge/"});
    call(&r, "mic-key", PAIR, input.clone(), 403).await;
    for bad in [
        json!({"purpose":"device_record","management":true,"scopes":["owner"]}),
        json!({"purpose":"mobile_client","management":true,"allowed_sources":[]}),
    ] {
        call(&r, "desk-key", PAIR, bad, 403).await;
    }
    call(&r, "desk-key", PAIR, json!({"purpose":"remote_sync"}), 400).await;
    call(
        &r,
        "desk-key",
        PAIR,
        json!({"purpose":"mobile_client","management":true,"base_url":"http://192.0.2.1"}),
        400,
    )
    .await;
    let link = call(&r, "desk-key", PAIR, input.clone(), 200).await;
    assert!(link["url"]
        .as_str()
        .unwrap()
        .starts_with("https://example.test/edge/mobile/#pair="));
    call(&r, "", CLAIM, json!({"secret":link["secret"]}), 409).await;
    let mobile = call(&r, "", CLAIM, claim(&link), 200).await;
    let key = mobile["token"].as_str().unwrap();
    call(&r, "", CLAIM, claim(&link), 409).await;
    let phone = db.verify_token(key).unwrap().unwrap();
    assert!(phone.is_owner());
    assert_ne!(phone.name, "desk");
    assert_ne!(key, "desk-key");
    let child = call(&r, key, PAIR, input.clone(), 200).await;
    let child = call(&r, "", CLAIM, claim(&child), 200).await;
    let child_key = child["token"].as_str().unwrap();
    assert_ne!(child_key, key);
    for path in ["/api/admin/tokens", "/api/admin/settings", "/api/admin/guided-settings",
                 "/api/admin/agents/access", "/api/admin/connections/options"] {
        call(&r, key, path, Value::Null, 200).await;
        call(&r, child_key, path, Value::Null, 200).await;
    }
    call(&r, key, "/api/admin/agents/access", json!({"enabled":false}), 200).await;
    call(&r, child_key, "/api/admin/agents/access", json!({"enabled":true}), 200).await;
    // Recorder token cannot manage tokens or create pairing links.
    call(&r, "mic-key", PAIR, input.clone(), 403).await;
    call(&r, "mic-key", "/api/admin/tokens", Value::Null, 403).await;
    call(&r, "mic-key", "/api/admin/plugins/transcription/enable", json!({}), 403).await;
    // Device pairing always issues full owner for mobile_client (no basic sub-scope mode).
    let plain = call(
        &r,
        "desk-key",
        PAIR,
        json!({"purpose":"mobile_client","name":"laptop","base_url":"https://example.test/edge/"}),
        200,
    )
    .await;
    let basic = call(&r, "", CLAIM, claim(&plain), 200).await;
    let basic_key = basic["token"].as_str().unwrap();
    assert_ne!(basic["token_name"], "laptop");
    assert!(db.verify_token(basic_key).unwrap().unwrap().is_owner());
    assert!(call(&r, key, "/api/memories", Value::Null, 200)
        .await
        .to_string()
        .contains("desktop-only"));
    for sid in ["session-a", "session-b"] {
        call(
            &r,
            "desk-key",
            "/api/context/report",
            json!({"session_id":sid,"message_id":sid,"turn":{"user":sid,"reply":"from desk"}}),
            200,
        )
        .await;
    }
    let path = "/api/context/list_agent_conversations";
    let query = json!({"session_id":"session-a"});
    let turns = call(&r, key, path, query.clone(), 200).await.to_string();
    assert!(turns.contains("from desk") && !turns.contains("session-b"));
    let todo = call(
        &r,
        "desk-key",
        "/api/todos",
        json!({"title":"from desktop"}),
        200,
    )
    .await;
    let path = format!("/api/todos/{}", todo["todo"]["id"].as_str().unwrap());
    let change = json!({"status":"done","version":1});
    call(&r, key, &path, change.clone(), 200).await;
    call(&r, key, &path, change, 409).await;
    let reopened = build_router(AppState::new(&cfg).unwrap());
    for tok in ["desk-key", key] {
        let list = call(&reopened, tok, "/api/todos", Value::Null, 200).await;
        assert_eq!(list["items"][0]["status"], "done");
        assert_eq!(list["count"], 1);
    }
    for id in ["beta", "gamma"] {
        call(
            &reopened,
            "desk-key",
            "/api/projects",
            json!({"id":id,"display_name":id}),
            200,
        )
        .await;
        call(
            &reopened,
            "desk-key",
            "/api/context/report",
            json!({"project_id":id,"session_id":"s","turn":{"user":id,"reply":"answer"}}),
            200,
        )
        .await;
        call(
            &reopened,
            "desk-key",
            "/api/todos",
            json!({"project_id":id,"title":id}),
            200,
        )
        .await;
        assert!(call(
            &reopened,
            key,
            &format!("/api/projects/{id}/turns"),
            Value::Null,
            200
        )
        .await
        .to_string()
        .contains("answer"));
        assert_eq!(
            call(
                &reopened,
                key,
                &format!("/api/todos?project_id={id}"),
                Value::Null,
                200
            )
            .await["count"],
            1
        );
        call(
            &reopened,
            basic_key,
            &format!("/api/projects/{id}/turns"),
            Value::Null,
            200,
        )
        .await;
    }
    assert_eq!(
        call(&reopened, key, "/api/todos", Value::Null, 200).await["count"],
        3
    );
    call(&reopened, key, "/api/admin/tokens", Value::Null, 200).await;
    let devices = call(
        &reopened,
        "desk-key",
        "/api/admin/devices",
        Value::Null,
        200,
    )
    .await;
    let id = format!("pair:{}", link["id"].as_str().unwrap());
    let device = devices["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == id)
        .unwrap();
    assert_eq!(device["kind"], "mobile_management");
    assert_eq!(device["name"], "移动浏览器");
    let deleted = reopened
        .clone()
        .oneshot(
            Request::delete(format!("/api/admin/devices/{id}"))
                .header("authorization", "Bearer desk-key")
                .header("x-memobaton-admin", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.status(), 200);
    call(&reopened, basic_key, "/api/memories", Value::Null, 200).await;
    call(&reopened, key, "/api/memories", Value::Null, 401).await;
    call(&reopened, key, PAIR, input, 401).await;
    call(&reopened, child_key, "/api/admin/tokens", Value::Null, 200).await;
    call(&reopened, "desk-key", "/api/admin/tokens", Value::Null, 200).await;
}

#[tokio::test]
async fn mobile_project_can_resume_only_the_granted_project() {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("desk", "desk-key", &["owner"], "console")
        .unwrap();
    let r = build_router(state.clone());
    for id in ["demo", "other"] {
        call(
            &r,
            "desk-key",
            "/api/projects",
            json!({"id":id,"display_name":id}),
            200,
        )
        .await;
        call(&r,"desk-key","/api/context/report",json!({"project_id":id,"message_id":id,"session_id":"session","turn":{"user":id,"reply":"start"}}),200).await;
    }
    // Device pairing no longer creates restricted project-scoped mobile tokens;
    // single-project agents use /api/admin/tokens and remain strictly isolated.
    call(&r,"desk-key",PAIR,json!({"purpose":"mobile_client","scopes":["memory:read","memory:write","commitments:read","commitments:write","project:demo"]}),403).await;
    state
        .store
        .insert_token("demo-agent", "demo-agent-key", &["memory:read","memory:write","commitments:read","commitments:write","project:demo"], "agent")
        .unwrap();
    let key = "demo-agent-key";
    assert!(call(&r, key, "/api/projects/demo/turns", Value::Null, 200)
        .await
        .to_string()
        .contains("start"));
    // The demo-only token cannot read another project.
    call(&r, key, "/api/projects/other/turns", Value::Null, 403).await;
    call(&r,key,"/api/context/report",json!({"project_id":"demo","message_id":"phone1","session_id":"session","turn":{"user":"update","reply":"mobile result"}}),200).await;
    assert!(
        call(&r, "desk-key", "/api/projects/demo/turns", Value::Null, 200)
            .await
            .to_string()
            .contains("mobile result")
    );
}

#[tokio::test]
async fn static_mobile_is_separate_and_optional() {
    let (tmp, mut cfg) = setup();
    let web = tmp.0.join("web");
    let mobile = tmp.0.join("phone");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::create_dir_all(mobile.join("assets")).unwrap();
    std::fs::write(web.join("index.html"), "desk").unwrap();
    std::fs::write(mobile.join("index.html"), "phone").unwrap();
    std::fs::write(mobile.join("assets/app.js"), "script").unwrap();
    cfg.web_dir = Some(web);
    let state = AppState::new(&cfg).unwrap();
    call(
        &build_router(state.clone()),
        "",
        "/mobile/",
        Value::Null,
        404,
    )
    .await;
    let r = build_router_with_mobile(state, Some(mobile));
    for (path, expected) in [
        ("/", "desk"),
        ("/mobile/", "phone"),
        ("/mobile/notes", "phone"),
        ("/mobile/assets/app.js", "script"),
    ] {
        let res = r
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(
            res.into_body().collect().await.unwrap().to_bytes(),
            expected
        );
    }
    let redir = r
        .clone()
        .oneshot(Request::get("/mobile").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(redir.headers()["location"], "/mobile/");
    call(&r, "", "/mobile/assets/missing.js", Value::Null, 404).await;
    call(&r, "", "/mobile/%2e%2e/index.html", Value::Null, 400).await;
    call(&r, "", "/api/memories", Value::Null, 401).await;
}

#[tokio::test]
async fn lan_pairing_and_advertisement_keep_owner_and_instance_guards() {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("desk", "desk-key", &["owner"], "console")
        .unwrap();
    state
        .store
        .insert_token("mic", "mic-key", &["transcript:write"], "recorder")
        .unwrap();
    let r = build_router(state.clone());
    let path = "/api/admin/network/advertised";
    let body = json!({"urls":["http://192.168.0.22:8766"]});
    call(&r, "mic-key", path, body.clone(), 403).await;
    call(&r, "desk-key", path, body.clone(), 200).await;
    for bad in [
        "http://public.example",
        "http://10.0.0.1.example.org",
        "http://192.0.2.12",
        "http://[2001:db8::8]",
        "http://user@10.1.2.3",
        "http://10.1.2.3?secret=x",
    ] {
        call(&r, "desk-key", path, json!({"urls":[bad]}), 400).await;
    }
    for status in ["/api/core/status", "/api/status", "/api/core/runtime"] {
        assert_eq!(
            call(&r, "desk-key", status, Value::Null, 200).await["advertised_urls"],
            body["urls"]
        );
    }
    for url in [
        "http://192.168.0.22:8766",
        "http://172.16.0.1",
        "http://[fd00::1]:8800",
    ] {
        let data = json!({"purpose":"mobile_client","management":true,"base_url":url});
        call(&r, "mic-key", PAIR, data.clone(), 403).await;
        let lan = call(&r, "desk-key", PAIR, data, 200).await;
        assert!(lan["url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{url}/mobile/#pair=")));
        let mut wrong = claim(&lan);
        wrong["expected_instance_id"] = json!("other");
        call(&r, "", CLAIM, wrong, 409).await;
        let claimed = call(&r, "", CLAIM, claim(&lan), 200).await;
        call(
            &r,
            claimed["token"].as_str().unwrap(),
            "/api/admin/tokens",
            Value::Null,
            200,
        )
        .await;
        call(&r, "", CLAIM, claim(&lan), 409).await;
    }
    for purpose in ["mobile_client", "device_record"] {
        call(
            &r,
            "desk-key",
            PAIR,
            json!({"purpose":purpose,"base_url":"http://example.org"}),
            400,
        )
        .await;
    }
}

#[tokio::test]
async fn only_personal_sessions_can_review_and_correct_voice_suggestions() {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    let db = &state.store;
    db.insert_token("desk", "desk", &["owner"], "console")
        .unwrap();
    db.insert_token(
        "admin",
        "admin",
        &["admin", "commitments:write", "transcript:write"],
        "agent",
    )
    .unwrap();
    db.insert_token(
        "project",
        "project",
        &[
            "project:work",
            "memory:read",
            "commitments:read",
            "commitments:write",
            "transcript:read",
        ],
        "agent",
    )
    .unwrap();
    db.insert_token("upload", "upload", &["transcript:write"], "recorder")
        .unwrap();
    let r = build_router(state.clone());
    let link = call(
        &r,
        "desk",
        PAIR,
        json!({"purpose":"mobile_client","management":true,"base_url":"https://example.test"}),
        200,
    )
    .await;
    let mobile = call(&r, "", CLAIM, claim(&link), 200).await;
    let key = mobile["token"].as_str().unwrap();
    let start = chrono::Utc::now();
    let quote = "原话：周五交预算表";
    let sid = db
        .insert_segment(
            "私人麦克风",
            "device",
            start,
            start + chrono::Duration::seconds(4),
            None,
            quote,
        )
        .unwrap();
    let mid = db
        .insert_memory(
            "私人麦克风",
            "device",
            "conversation",
            "讨论预算",
            None,
            start,
        )
        .unwrap();
    let details = json!({"segment_ids":[sid],"lines":[1],"polished_transcript":[{"text":quote}],"my_todos":["交预算表"],"my_todo_evidence":[sid],"decisions":["周五"]});
    db.with_conn(|c|{
        c.execute("INSERT INTO audio(source_id,path,started_at,duration_s) SELECT source_id,'private.wav',started_at,4 FROM segments WHERE id=?",[sid])?;
        c.execute("UPDATE segments SET speaker_label='我',audio_id=1 WHERE id=?",[sid])?;
        c.execute("DELETE FROM voice_retry WHERE segment_id=?",[sid])?;
        c.execute("UPDATE memories SET details=?1 WHERE id=?2",(details.to_string(),mid))?;
        c.execute("INSERT INTO voice_evidence VALUES(?1,?2)",(mid,sid))?;
        Ok(())
    }).unwrap();
    let wav = memobaton_core::audio::encode_wav(&[0; 320]);
    std::fs::write(db.audio_dir.join("private.wav"), &wav).unwrap();
    let response = r.clone().oneshot(Request::get("/api/recordings/1/audio")
        .header("authorization", format!("Bearer {key}"))
        .body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.into_body().collect().await.unwrap().to_bytes().as_ref(), wav);
    let segment = format!("/api/segments/{sid}");
    let scene = format!("/api/memories/m:{mid}");
    let todo = "/api/todos";
    let review = "/api/todos/suggestions";
    let item = call(&r, "desk", todo, Value::Null, 200).await["suggestions"][0].clone();
    assert_eq!(item["quote"], quote);
    assert_eq!(
        item["id"],
        call(&r, key, todo, Value::Null, 200).await["suggestions"][0]["id"]
    );
    let confirm =
        json!({"action":"confirm","id":item["id"],"project_id":"work","title":"公开标题"});
    let edit = json!({"text":"已取消","expected":{"text":quote,"speaker_label":"我","speaker_confirmed":false}});
    // Under the 4-category model, explicit `transcript:read` allows transcript text,
    // while raw audio (`/api/recordings/1/audio`) remains strictly owner-only (403).
    for tok in ["project", "upload"] {
        call(&r, tok, "/api/recordings/1/audio", Value::Null, 403).await;
        if tok == "upload" {
            call(&r, tok, "/api/segments?audio_id=1", Value::Null, 403).await;
        }
        call(&r, tok, review, confirm.clone(), 403).await;
        call(&r, tok, &segment, edit.clone(), 403).await;
        if tok != "upload" {
            assert_eq!(
                call(&r, tok, todo, Value::Null, 200).await["suggestions"],
                json!([])
            );
        }
    }
    call(&r, "project", &scene, Value::Null, 403).await;
    let _ = quote;
    let playback = call(&r, key, "/api/segments?audio_id=1", Value::Null, 200).await;
    assert!(playback["audio_started_at"].is_string());
    call(
        &r,
        "desk",
        "/api/projects",
        json!({"id":"work","display_name":"工作"}),
        200,
    )
    .await;
    call(&r, key, review, confirm.clone(), 200).await;
    call(&r, key, review, confirm, 409).await;
    call(&r, "project", &segment, json!({"text":"覆盖"}), 403).await;
    call(&r, key, &segment, edit.clone(), 200).await;
    call(&r, key, &segment, edit, 409).await;
    let corrected = call(&r, key, &scene, Value::Null, 200).await;
    assert_eq!(corrected["memory"]["needs_refresh"], true);
    assert!(corrected["memory"]["details"]["decisions"].is_null());
    assert_eq!(
        call(&r, "desk", todo, Value::Null, 200).await["items"][0]["voice_review_required"],
        true
    );
    let shared = call(&r, "project", todo, Value::Null, 200).await;
    assert_eq!(shared["items"][0]["title"], "公开标题");
    for private in [
        "voice_review_required",
        "私人麦克风",
        "预算表",
        "audio_id",
        "material_id",
    ] {
        assert!(!shared.to_string().contains(private));
    }

    // A second edit from the paired phone invalidates the owner's open review.
    let history = format!("{scene}/history");
    let first = call(&r, "desk", &history, Value::Null, 200).await;
    let review_body = |version: &Value| json!({
        "version":version, "text":"已核对预算安排", "reason":"对照原音",
        "reviewed_transcript":true
    });
    let again = json!({"text":"改到周一","expected":{
        "text":"已取消","speaker_label":"我","speaker_confirmed":false
    }});
    call(&r, key, &segment, again, 200).await;
    call(&r, "desk", &scene, review_body(&first["version"]), 409).await;
    let second = call(&r, "desk", &history, Value::Null, 200).await;
    assert_ne!(first["version"], second["version"]);
    assert_eq!(second["current"]["details"]["transcript_changed"], true);
    assert_eq!(call(&r, key, &scene, Value::Null, 200).await["memory"]["needs_refresh"], true);
    call(&r, "desk", &scene, review_body(&second["version"]), 200).await;
    let reviewed = call(&r, key, &scene, Value::Null, 200).await;
    assert!(reviewed["memory"].get("needs_refresh").is_none());
    assert!(reviewed["memory"]["details"].get("transcript_changed").is_none());
    assert_eq!(call(&r, "desk", todo, Value::Null, 200).await["items"][0]["voice_review_required"], true);

    let route = format!("{scene}/voice-review");
    call(&r, key, &route, Value::Null, 409).await;
    db.update_segment_text(sid, "第三次校对", "desk", "更正")
        .unwrap();
    let pending = call(&r, key, &route, Value::Null, 200).await;
    assert_eq!(pending.as_object().unwrap().len(), 2);
    assert_eq!(pending["text"], "已核对预算安排");
    let mut body = json!({"version":pending["version"],"text":"新预算","reviewed_transcript":true});
    for other in ["project", "upload"] {
        call(&r, other, &route, Value::Null, 403).await;
        call(&r, other, &route, body.clone(), 403).await;
    }
    call(&r, key, &history, Value::Null, 200).await;
    call(&r, "project", &scene, body.clone(), 403).await;
    call(
        &r,
        "project",
        &format!("{scene}/revert"),
        json!({"confirm":true}),
        403,
    )
    .await;
    for field in [
        "title",
        "reason",
        "my_todos",
        "project_id",
        "memory_id",
        "edit_id",
        "confirm",
    ] {
        let mut extra = body.clone();
        extra[field] = json!("unexpected");
        call(&r, key, &route, extra, 400).await;
    }
    let mut invalid = body.clone();
    invalid["text"] = json!("  转写已更正，请查看原文  ");
    call(&r, key, &route, invalid.clone(), 400).await;
    invalid["reason"] = json!("占位文字不可确认");
    call(&r, "desk", &scene, invalid, 400).await;
    let mut no_confirmation = body.clone();
    no_confirmation["reviewed_transcript"] = json!(false);
    call(&r, key, &route, no_confirmation, 400).await;
    let mut tool = review_body(&pending["version"]);
    tool["memory_id"] = json!(format!("m:{mid}"));
    call(&r, "desk", "/api/context/update_memory", tool, 400).await;
    let other = db
        .insert_memory("私人麦克风", "device", "summary", "非语音", None, start)
        .unwrap();
    call(
        &r,
        key,
        &format!("/api/memories/m:{other}/voice-review"),
        body.clone(),
        403,
    )
    .await;
    db.update_segment_text(sid, "第四次校对", "desk", "再更正")
        .unwrap();
    call(&r, key, &route, body.clone(), 409).await;
    let current = call(&r, key, &route, Value::Null, 200).await;
    body["version"] = current["version"].clone();
    let result = call(&r, key, &route, body.clone(), 200).await;
    assert_eq!(result["ok"], true);
    assert!(result.get("current").is_none());
    call(&r, key, &route, body.clone(), 409).await;
    let saved = call(&r, key, &scene, Value::Null, 200).await;
    assert_eq!(saved["memory"]["text"], "新预算");
    assert!(saved["memory"].get("needs_refresh").is_none());
    assert_eq!(call(&r, "project", todo, Value::Null, 200).await, shared);

    db.update_segment_text(sid, "第五次校对", "desk", "改权测试")
        .unwrap();
    body["version"] = call(&r, key, &route, Value::Null, 200).await["version"].clone();
    let revoked_link = call(
        &r,
        "desk",
        PAIR,
        json!({
            "purpose":"mobile_client","management":true,"base_url":"https://example.test"
        }),
        200,
    )
    .await;
    let revoked = call(&r, "", CLAIM, claim(&revoked_link), 200).await;
    let old = db
        .verify_token(revoked["token"].as_str().unwrap())
        .unwrap()
        .unwrap();
    db.revoke_token(&old.name).unwrap();
    let mut stale = body.clone();
    stale["memory_id"] = json!(format!("m:{mid}"));
    assert!(matches!(
        db.handoff(&old, "review_voice_summary", &stale),
        Err(memobaton_core::handoff::HandoffError::Forbidden)
    ));
    let actor = db.verify_token(key).unwrap().unwrap();
    // Downgrade to a non-owner token; verify review/audio/token management are all denied.
    db.update_token(
        actor.id,
        Some(vec!["memory:read".into(), "transcript:write".into()]),
        None,
        None,
    )
    .unwrap();
    call(&r, key, "/api/admin/tokens", Value::Null, 403).await;
    call(&r, key, &route, body.clone(), 403).await;
    call(&r, key, "/api/recordings/1/audio", Value::Null, 403).await;
    body["memory_id"] = json!(format!("m:{mid}"));
    assert!(matches!(
        db.handoff(&actor, "review_voice_summary", &body),
        Err(memobaton_core::handoff::HandoffError::Forbidden)
    ));
    db.revoke_token(&actor.name).unwrap();
    call(&r, key, &route, Value::Null, 401).await;
    call(&r, key, &route, body.clone(), 401).await;
    assert!(matches!(
        db.handoff(&actor, "review_voice_summary", &body),
        Err(memobaton_core::handoff::HandoffError::Forbidden)
    ));
    assert_eq!(
        call(&r, "desk", &scene, Value::Null, 200).await["memory"]["needs_refresh"],
        true
    );
}

#[tokio::test]
async fn anonymous_local_mode_never_serves_private_audio_or_voice_review() {
    let (_tmp, mut cfg) = setup();
    cfg.require_token = false;
    let state = AppState::new(&cfg).unwrap();
    assert!(!state.effective_require_token());
    let r = build_router(state.clone());
    for path in [
        "/api/admin/voiceprint/profiles/1/audio",
        "/api/admin/voiceprint/pending/1/audio",
        "/api/memories/m:1/voice-review",
    ] {
        call(&r, "", path, Value::Null, 401).await;
    }
    call(&r, "", "/api/recordings/1/audio", Value::Null, 403).await;
    call(&r, "", "/api/memories/m:1/voice-review", json!({}), 401).await;
}

async fn paired_voice_fixture() -> (Temp, std::sync::Arc<AppState>, Router, String) {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    let db = &state.store;
    db.insert_token("desk", "desk", &["owner"], "console")
        .unwrap();
    db.insert_token("mic", "mic", &["transcript:write"], "recorder")
        .unwrap();
    let r = build_router(state.clone());
    let link = call(
        &r,
        "desk",
        PAIR,
        json!({"purpose":"mobile_client","management":true,"base_url":"https://example.test"}),
        200,
    )
    .await;
    let mobile = call(&r, "", CLAIM, claim(&link), 200).await;
    (_tmp, state, r, mobile["token"].as_str().unwrap().to_owned())
}

async fn upload_clip(r: &Router, start: i64, offset: i64) {
    let r = r.clone();
    let req = Request::post("/api/recordings")
        .header("authorization", "Bearer mic")
        .header("recording-id", format!("{offset:024x}"))
        .header("recorded-at-ms", start + offset * 1000)
        .body(Body::from(vec![1u8; 128000]))
        .unwrap();
    assert_eq!(r.oneshot(req).await.unwrap().status(), 204);
}
fn recognize_clip(db: &memobaton_core::store::Store, speaker: &str, text: &str) -> (i64, i64) {
    use memobaton_core::asr::AsrUtterance;
    let rec = db.next_pending_transcription().unwrap().unwrap();
    let ids = db
        .commit_recognition(
            rec.audio_id,
            rec.source_id,
            &rec.started_at,
            &rec.ended_at,
            &[AsrUtterance {
                start_ms: 0,
                end_ms: 4000,
                text: text.into(),
                language: None,
            }],
            &[Some(speaker.into())],
            false,
            true,
        )
        .unwrap();
    (rec.audio_id, ids[0])
}

#[tokio::test]
async fn paired_review_stays_current_until_linked_evidence_is_corrected() {
    use memobaton_core::llm::MockLlmProvider;
    use std::sync::Arc;

    let (_tmp, state, r, token) = paired_voice_fixture().await;
    let key = token.as_str();
    let db = &state.store;
    let start = chrono::Utc::now().timestamp_millis() - 300_000;
    upload_clip(&r, start, 0).await;
    let (_, first) = recognize_clip(db, "我", "我周五提交预算表");
    upload_clip(&r, start, 8).await;
    let (_, last) = recognize_clip(db, "小王", "我收到消息了");
    state
        .organizer
        .set_provider_override(Some(Arc::new(MockLlmProvider::fixed(
            "offline",
            &json!({"summary":"周五交表","decisions":["周五交表"],"my_todos":["周五提交预算表"],"my_todo_lines":[1]}).to_string(),
        ))));
    assert_eq!(
        state
            .organizer
            .organize_now("manual")
            .await
            .created_memories,
        1
    );
    let scene = "/api/memories/m:1";
    let route = "/api/memories/m:1/voice-review";
    let todo = "/api/todos";
    let suggestion = call(&r, key, todo, Value::Null, 200).await["suggestions"][0].clone();
    assert_eq!(suggestion["title"], "周五提交预算表");
    call(
        &r,
        key,
        "/api/todos/suggestions",
        json!({"action":"confirm","id":suggestion["id"],"title":"本人确认事项"}),
        200,
    )
    .await;
    call(
        &r,
        "desk",
        scene,
        json!({"version":0,"text":"手工摘要","reason":"核对"}),
        200,
    )
    .await;
    db.update_segment_text(first, "我周五交预算表", "desk", "校对")
        .unwrap();
    let old = call(&r, key, route, Value::Null, 200).await;
    let review = |snapshot: &Value| json!({"version":snapshot["version"],"text":"改为周一交表","reviewed_transcript":true});

    upload_clip(&r, start, 4).await;
    let (audio, middle) = recognize_clip(db, "我", "不对，改为周一");
    assert_eq!(call(&r, key, route, Value::Null, 200).await, old);
    assert_eq!(db.get_segment_by_id(middle).unwrap().unwrap().text, "不对，改为周一");
    db.update_segment_text(last, "我收到了消息", "desk", "校对")
        .unwrap();
    call(&r, key, route, review(&old), 409).await;
    let current = call(&r, key, route, Value::Null, 200).await;
    assert_ne!(current["version"], old["version"]);
    assert_eq!(current["text"], "手工摘要");
    let detail = call(&r, key, scene, Value::Null, 200).await;
    assert_eq!(detail["memory"]["needs_refresh"], true);
    assert_eq!(
        detail["memory"]["details"]["segment_ids"],
        json!([first, last])
    );
    assert_eq!(
        detail["segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["我周五交预算表", "我收到了消息"]
    );
    upload_clip(&r, start, 4).await;
    assert!(db.next_pending_transcription().unwrap().is_none());
    assert_eq!(call(&r, key, route, Value::Null, 200).await, current);
    call(&r, key, route, review(&current), 200).await;
    call(&r, key, route, Value::Null, 409).await;
    let tasks = call(&r, key, todo, Value::Null, 200).await;
    assert_eq!(tasks["items"][0]["title"], "本人确认事项");
    assert_eq!(tasks["items"][0]["voice_review_required"], true);
    assert_eq!(tasks["suggestions"], json!([]));

    // A fresh Range request must recheck access even for the same recording.
    let probe = || {
        r.clone().oneshot(
            Request::get(format!("/api/recordings/{audio}/audio"))
                .header("authorization", format!("Bearer {key}"))
                .header("range", "bytes=0-4095")
                .body(Body::empty())
                .unwrap(),
        )
    };
    let partial = probe().await.unwrap();
    assert_eq!(partial.status(), 206);
    assert_eq!(partial.headers()["content-range"], "bytes 0-4095/128044");
    let actor = db.verify_token(key).unwrap().unwrap();
    db.revoke_token(&actor.name).unwrap();
    assert_eq!(probe().await.unwrap().status(), 401);

    db.delete_recording_with_segments(audio).unwrap();
    let after = db.counts().unwrap();
    upload_clip(&r, start, 4).await;
    assert_eq!(db.counts().unwrap(), after);
    assert!(db.get_recording(audio).unwrap().is_none());
}

#[tokio::test]
async fn paused_manual_voice_sample_requires_live_management_and_recorder() {
    use memobaton_core::ops;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    struct Synthetic(Arc<AtomicBool>);
    impl ops::VoiceprintProvider for Synthetic {
        fn name(&self) -> &str { "fixture" }
        fn is_available(&self) -> bool { self.0.load(Ordering::Relaxed) }
        fn is_loaded(&self) -> bool { self.is_available() }
        fn unload(&self) {}
        fn asset_bytes(&self) -> u64 { 0 }
        fn enroll_pcm(&self, _: &[u8]) -> Result<Vec<f32>, String> { Ok(vec![1., 0.]) }
        fn identify_pcm(&self, _: &[u8], _: &[(String, Vec<f32>)]) -> Result<Option<(String, f32)>, String> { Ok(None) }
    }
    let (_tmp, state, router, key) = paired_voice_fixture().await;
    drop(router);
    let ready = Arc::new(AtomicBool::new(false));
    let mut state = Arc::into_inner(state).expect("isolated voiceprint fixture");
    state.voiceprint = Arc::new(Synthetic(ready.clone()));
    let state = Arc::new(state);
    let db = &state.store;
    db.insert_token("plain", "plain", &["transcript:write"], "recorder").unwrap();
    assert!(!ops::get_listening_status(db).unwrap().paused);
    ops::set_listening_paused(db, true, Some("fixture")).unwrap();
    let router = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let route = "/api/recordings/voice-sample";
    let pcm: Vec<u8> = (0..64000)
        .flat_map(|i| (((i as f64 * 0.1).sin() * 2000.0) as i16).to_le_bytes()).collect();
    let post = |path: &str, token: &str| http.post(format!("{base}{path}")).bearer_auth(token)
        .header("x-memobaton-admin", "1").header("x-memobaton-instance-id", &state.instance_id)
        .header("recording-id", "1234567890abcdef12345678").body(pcm.clone());
    for token in ["mic", "plain"] {
        let denied = post(route, token).send().await.unwrap();
        assert_eq!(denied.status(), 503);
        assert_eq!(denied.headers()["x-memobaton-error"], "recording_paused");
    }
    for token in ["mic", &key] {
        assert_eq!(post("/api/recordings?client=phone", token).send().await.unwrap().status(), 503);
    }
    let local = || post(route, "desk").header("x-memobaton-recorder", "Bearer mic");
    assert_eq!(post(route, "plain").header("x-memobaton-recorder", "Bearer mic").send().await.unwrap().status(), 403);
    let local_row = local().send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(local_row["source"], "mic");
    let upload = || post(route, &key);
    let quiet: Vec<u8> = (0..64000)
        .flat_map(|i| (((i as f64 * 0.1).sin() * 8.0) as i16).to_le_bytes()).collect();
    let weak = upload().body(quiet).send().await.unwrap();
    assert_eq!(weak.status(), 400);
    assert_eq!(weak.headers()["x-memobaton-error"], "invalid_audio");
    let row = upload().send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    let pending = format!("{base}/api/admin/voiceprint/pending");
    let id = row["pending_id"].as_str().unwrap();
    let other = local_row["pending_id"].as_str().unwrap();
    let get = |url: &str| http.get(url).bearer_auth(&key);
    let save = |id: &str, body: Value| http.post(format!("{pending}/{id}")).bearer_auth(&key)
        .header("x-memobaton-admin", "1").json(&body);
    let confirm = json!({"action":"confirm","speaker_label":"Test"});
    assert_eq!(get(&pending).send().await.unwrap().status(), 200);
    assert_eq!(get(&format!("{pending}/{other}/audio")).send().await.unwrap().status(), 200);
    for action in [confirm.clone(), json!({"action":"reject"}), json!({"action":"confirm","replace_profile_id":"fake"})] {
        assert_eq!(post(&format!("/api/admin/voiceprint/pending/{other}"), "plain")
            .json(&action).send().await.unwrap().status(), 403);
    }
    assert_eq!(save(id, confirm.clone()).send().await.unwrap().status(), 424);
    assert_eq!(get(&format!("{pending}/{id}/audio")).send().await.unwrap().status(), 200);
    ready.store(true, Ordering::Relaxed);
    assert_eq!(save(id, confirm).send().await.unwrap().status(), 200);
    let read = get(&format!("{pending}?sample_id={id}")).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(read["items"][0]["id"], id);
    assert_eq!(read["items"][0]["resolved_label"], "Test");
    let profiles = get(&format!("{base}{route}/profiles")).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(profiles["profiles"][0]["label"], "Test");
    assert_eq!(profiles["profiles"][0].as_object().unwrap().len(), 2);
    let append = json!({"action":"append","speaker_label":"Test","append_profile_id":profiles["profiles"][0]["id"]});
    let resolve = |id: &str| post(&format!("/api/admin/voiceprint/pending/{id}"), "desk").json(&append);
    let duplicate = resolve(other).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(duplicate["duplicate_clip"], true);
    assert_eq!(duplicate["status"], "confirmed");
    assert!(ops::pending_voice_sample_pcm(db, other).unwrap().is_none());
    assert!(ops::list_pending_voiceprints(db, false).unwrap().is_empty());
    assert_eq!(resolve(other).send().await.unwrap().status(), 409);
    assert_eq!(ops::list_voiceprint_profiles(db).unwrap()[0].samples.len(), 1);
    let mut changed = pcm.clone();
    changed[0] ^= 1;
    let next = ops::save_pending_voice_sample(db, "mic", "mobile", &changed).unwrap();
    assert_eq!(resolve(&next.id).send().await.unwrap().status(), 200);
    let again = ops::save_pending_voice_sample(db, "mic", "mobile", &changed).unwrap();
    let duplicate = resolve(&again.id).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(duplicate["duplicate_clip"], true);
    assert_eq!(ops::list_voiceprint_profiles(db).unwrap()[0].samples.len(), 2);
    state.plugins.disable("capture_http").unwrap();
    let disabled = upload().send().await.unwrap();
    assert_eq!(disabled.status(), 503);
    assert_eq!(disabled.headers()["x-memobaton-error"], "recording_disabled");
    assert!(db.revoke_token("mic").unwrap());
    assert_eq!(local().send().await.unwrap().status(), 401);
    let listening = ops::get_listening_status(db).unwrap();
    assert!(listening.paused);
    assert_eq!(listening.reason.as_deref(), Some("fixture"));
    server.abort();
}

#[tokio::test]
async fn paired_owner_can_control_intake_and_remains_a_distinct_recorder() {
    let (_tmp, cfg) = setup();
    let state = AppState::new(&cfg).unwrap();
    let db = &state.store;
    db.insert_token("desk", "desk-key", &["owner"], "desktop-console").unwrap();
    db.insert_token("mic", "mic-key", &["transcript:write"], "recorder").unwrap();
    db.insert_token("project", "project-key", &["transcript:write", "project:p"], "agent").unwrap();
    db.insert_token("old", "old-key", &["transcript:write"], "recorder").unwrap();
    db.revoke_token("old").unwrap();
    let r = build_router(state.clone());
    let link = call(&r, "desk-key", PAIR, json!({
        "purpose":"mobile_client", "management":true, "base_url":"https://example.test/"
    }), 200).await;
    let mobile = call(&r, "", CLAIM, claim(&link), 200).await;
    let key = mobile["token"].as_str().unwrap();
    let phone = db.verify_token(key).unwrap().unwrap();
    assert!(db.principal_by_id(phone.id).unwrap().is_none());
    let path = "/api/admin/listening/sources";
    call(&r, "mic-key", path, Value::Null, 403).await;
    call(&r, "mic-key", path, json!({"name":phone.name, "paused":true}), 403).await;
    for paused in [true, false] {
        call(&r, key, path, json!({"name":phone.name, "paused":paused}), 200).await;
        let list = call(&r, "desk-key", path, Value::Null, 200).await;
        let items = list["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|i| i["name"] == "mic" && i["paused"] == false));
        assert!(items.iter().any(|i| i["name"] == phone.name && i["paused"] == paused && i["label"] == "移动浏览器"));
        call(&r, key, "/api/recordings/status?client=phone", Value::Null, if paused { 503 } else { 200 }).await;
        call(&r, "mic-key", "/api/recordings/status", Value::Null, 200).await;
    }
    state.plugins.stop_all_workers();
}
