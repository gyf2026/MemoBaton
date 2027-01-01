use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::Utc;
use memobaton_core::llm::MockLlmProvider;
use memobaton_core::store::generate_uuid_v4;
use memobaton_server::api::build_router;
use memobaton_server::{AppState, ServerConfig};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

async fn call_json(
    router: &axum::Router,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    let req = if let Some(val) = body {
        b = b
            .header("content-type", "application/json")
            .header("x-memobaton-admin", "1");
        b.body(Body::from(val.to_string())).unwrap()
    } else {
        b.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn mcp_call(router: &axum::Router, token: &str, tool: &str, args: Value) -> (StatusCode, Value) {
    call_json(
        router,
        "POST",
        "/mcp",
        token,
        Some(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool, "arguments": args }
        })),
    )
    .await
}

#[tokio::test]
async fn four_category_isolation_and_per_source_profile() {
    let dir = std::env::temp_dir().join(format!("memobaton-4cat-{}", generate_uuid_v4()));
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let store = state.store.clone();
    state.organizer.set_provider_override(Some(Arc::new(MockLlmProvider::fixed(
        "mock-profile",
        "- 偏好：使用中文沟通，项目改动单独开分支。",
    ))));
    let router = build_router(state.clone());

    let now = Utc::now();
    store
        .insert_memory("mic", "device", "summary", "私人现实活动：午饭后去牙科诊所", Some("牙科"), now)
        .unwrap();
    store
        .insert_memory("mic", "device", "conversation", "家庭聚餐安排", Some("聚餐"), now)
        .unwrap();
    let owner_token = "tok-owner";
    store.insert_token("owner", owner_token, &["owner"], "console").unwrap();
    store
        .insert_token("proj-agent", "tok-proj", &["project:read", "project:write"], "mcp")
        .unwrap();
    store
        .insert_token("todo-agent", "tok-todo", &["commitments:read", "commitments:write"], "mcp")
        .unwrap();
    store
        .insert_token("act-agent", "tok-act", &["activity:read"], "mcp")
        .unwrap();
    store
        .insert_token("act-tr-agent", "tok-act-tr", &["activity:read", "transcript:read"], "mcp")
        .unwrap();
    store
        .insert_token("prof-a", "tok-prof-a", &["profile:read", "profile:write"], "mcp")
        .unwrap();
    store
        .insert_token("prof-b", "tok-prof-b", &["profile:read", "profile:write"], "mcp")
        .unwrap();

    // Create a project via owner.
    let (st, proj) = call_json(&router, "POST", "/api/projects", owner_token, Some(json!({"id":"alpha","display_name":"Alpha"}))).await;
    assert_eq!(st, StatusCode::OK, "{proj}");
    let project_id = "alpha".to_string();

    // 1. Project Agent: can read/write ALL projects and non-project Agent sessions,
    //    but MUST NOT access personal activity, transcripts, todos, profile, or project organize!
    let (st, _) = mcp_call(&router, "tok-proj", "get_handoff", json!({"project_id": project_id})).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = mcp_call(
        &router,
        "tok-proj",
        "report",
        json!({"project_id": project_id, "session_id": "s1", "message_id": "m1", "turn": {"user": "设计登录页", "reply": "好的"}}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = mcp_call(&router, "tok-proj", "get_handoff", json!({})).await;
    assert_eq!(st, StatusCode::OK);

    // Must NOT see personal voice memory via recall(query) without project_id!
    let (st, body) = mcp_call(&router, "tok-proj", "recall", json!({"query": "牙科"})).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains("牙科"), "project-only agent leaked personal activity: {body}");

    // Must NOT call get_recent_focus, get_profile, list_todos, get_transcripts, or /projects/{id}/organize.
    let (_, r) = mcp_call(&router, "tok-proj", "get_recent_focus", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-proj", "get_profile", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-proj", "list_todos", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-proj", "get_transcripts", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (st, _) = call_json(&router, "POST", &format!("/api/projects/{project_id}/organize"), "tok-proj", Some(json!({}))).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Commitments Agent: can create & list todos, CANNOT read projects/activity/profile.
    let (st, created) = mcp_call(&router, "tok-todo", "create_todo", json!({"title": "买牛奶", "message_id": "t1"})).await;
    assert_eq!(st, StatusCode::OK, "{created}");
    assert!(created.to_string().contains("买牛奶"));
    let (_, r) = mcp_call(&router, "tok-todo", "get_handoff", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-todo", "get_recent_focus", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-todo", "get_profile", json!({})).await;
    assert_eq!(r["result"]["isError"], true);

    // 3. Activity Agent: can search unified timeline memories, CANNOT read transcripts/profile/projects/todos.
    let (st, act_res) = mcp_call(&router, "tok-act", "recall", json!({"query": "牙科"})).await;
    assert_eq!(st, StatusCode::OK);
    assert!(act_res.to_string().contains("牙科"), "activity agent should see voice summary: {act_res}");
    let (_, r) = mcp_call(&router, "tok-act", "get_transcripts", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-act", "get_profile", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-act", "list_todos", json!({})).await;
    assert_eq!(r["result"]["isError"], true);
    let (st, _) = call_json(&router, "GET", "/api/segments/1/audio", "tok-act-tr", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "raw audio must never be exposed to Agents");

    // 4. Profile Agents: per-source storage, query by agent label WITHOUT LLM, then LLM synthesize.
    let (st, _) = mcp_call(
        &router,
        "tok-prof-a",
        "upsert_profile",
        json!({"category": "preference", "fact_key": "lang", "statement": "代码注释用英文"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = mcp_call(
        &router,
        "tok-prof-b",
        "upsert_profile",
        json!({"category": "preference", "fact_key": "lang", "statement": "沟通默认中文"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Query all sources and filter by agent label before LLM synthesis.
    let (st, all_prof) = call_json(&router, "GET", "/api/profile", "tok-prof-a", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(all_prof["facts"].as_array().unwrap().len(), 2);
    assert!(all_prof["synthesized"].is_null());

    let (st, only_b) = mcp_call(&router, "tok-prof-a", "get_profile", json!({"agent": "prof-b"})).await;
    assert_eq!(st, StatusCode::OK);
    assert!(only_b.to_string().contains("沟通默认中文"));
    assert!(!only_b.to_string().contains("代码注释用英文"));

    // Owner triggers synthesis.
    let (st, synth) = call_json(&router, "POST", "/api/admin/profile/synthesize", owner_token, Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{synth}");
    assert!(synth.to_string().contains("单独开分支"));
    let synth_id = synth["synthesized"]["memory_id"].as_i64().unwrap();

    // Profile Agent CANNOT read activity memories via detail, search, timeline, or recall.
    let (st, _) = call_json(&router, "GET", "/api/memories/1", "tok-prof-a", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "profile-only agent must not fetch activity memory by id");
    let (st, search_res) = call_json(&router, "GET", "/api/memories/search?q=牙科", "tok-prof-a", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!search_res.to_string().contains("牙科"), "profile-only agent leaked activity via search: {search_res}");
    let (st, _) = call_json(&router, "GET", "/api/memories?kind=timeline", "tok-prof-a", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "profile-only agent must not access voice timeline devices");
    let (_, r) = mcp_call(&router, "tok-prof-a", "recall", json!({"query": "牙科", "kind": "summary"})).await;
    assert_eq!(r["result"]["isError"], true);
    let (_, r) = mcp_call(&router, "tok-prof-a", "recall", json!({"query": "牙科"})).await;
    assert!(!r.to_string().contains("牙科"), "profile-only agent leaked activity: {r}");

    // Activity Agent CANNOT read synthesized profile memory by id or via recall(kind="profile").
    let (st, _) = call_json(&router, "GET", &format!("/api/memories/{synth_id}"), "tok-act", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "activity-only agent must not fetch profile memory by id");
    let (_, r) = mcp_call(&router, "tok-act", "recall", json!({"query": "分支", "kind": "profile"})).await;
    assert_eq!(r["result"]["isError"], true);

    // 5. Verify agent_preset("both") returns clean 4-category defaults (NO activity, NO profile, NO agent:shared).
    let (st, created_preset) = call_json(
        &router,
        "POST",
        "/api/admin/tokens",
        owner_token,
        Some(json!({"name": "preset-test", "scopes": [], "agent_usage": "both"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{created_preset}");
    let preset_scopes = created_preset["scopes"].as_array().unwrap();
    let names: Vec<&str> = preset_scopes.iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(names, vec!["project:read", "project:write", "commitments:read", "commitments:write"]);

    let _ = std::fs::remove_dir_all(&dir);
}
