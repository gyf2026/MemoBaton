import assert from "node:assert/strict";
import test from "node:test";
import {
  sessionTitle,
  sessionsFor,
  accessState,
  advertised,
  approvalKey,
  composeTokenScopes,
  CROSS_SOURCE_SCOPE,
  describeTokenVisibility,
  detectPreset,
  endpoint,
  formatAllowedSources,
  formatBytes,
  formatLocalTime,
  fullDayHeading,
  groupByLocalDay,
  groupProjectSessions,
  groupTodosByDay,
  isCompletedProgressLine,
  isLocalHubTarget,
  isOrganizeModelReady,
  jobStatusLabel,
  llmBadge,
  loadPinnedProjects,
  localClockTime,
  localDayKey,
  modelSourceStatusLabel,
  normalizeResourcePacks,
  onboardingPrompt,
  sceneLabel,
  parseAllowedSources,
  parseSegmentNumericId,
  progressLines,
  recentRows,
  resolveAllowedSourcesDraft,
  sameLlmEndpoint,
  savePinnedProjects,
  shortDayLabel,
  sourceLabel,
  splitTokenScopes,
  summarizeAgentStatus,
  summarizeOrganizeStatus,
  summarizeVoiceStatus,
  speakerDisplay,
  todoTags,
  upsertSavedTarget,
} from "../../shared/ui/domain.ts";
import { encodeQrMatrix, qrSvgPath } from "../../shared/ui/qr.ts";

test("session identity includes source and derives the filtered count", () => {
  const a = {
    session_id: "same",
    agent: "agent:1",
    first_user_preview: "用户原文",
  };
  const b = { ...a, agent: "agent:2", title: "会话标题" };
  assert.equal(sessionsFor([a, b, a], "").length, 2);
  assert.deepEqual(sessionsFor([a, b, a], b.agent), [b]);
  assert.equal(sessionTitle(b), "会话标题");
  assert.equal(
    sessionTitle({ ...a, title: "title:" + "a".repeat(32) }),
    "用户原文",
  );
});
test("no implicit grant from config, names or past activity", () => {
  const t = {
    id: 1,
    name: "Codex",
    scopes: ["memory:read"],
    revoked_at: null,
    display_name: "Codex",
    client: "codex",
    via: "admin-api",
    created_at: "",
    allowed_sources: null,
  };
  assert.equal(
    accessState(t, [{ token_id: 2, authorized: true }]).authorized,
    false,
  );
  const row = { token_id: 1, authorized: true };
  assert.equal(accessState(t, [row]).last, null);
  assert.equal(
    accessState({ ...t, revoked_at: "now" }, [row]).authorized,
    false,
  );
});
test("deduplicate progress without hiding original todos", () => {
  assert.deepEqual(
    progressLines(
      ["提交报告。", "完成校对", "完成校对"],
      [{ id: "1", title: "提交报告", status: "open" }],
    ),
    ["完成校对"],
  );
  assert.deepEqual(progressLines(null, []), []);
  assert.deepEqual(recentRows([], []), []);
});
test("advertised URLs reject credentials, insecure hosts and loopback", () => {
  assert.deepEqual(
    advertised([
      "http://example.invalid",
      "http://192.168.1.7:8766",
      "https://localhost",
      "https://x:y@example.invalid",
      "https://example.invalid/mcp",
      "https://example.invalid/",
    ]),
    ["http://192.168.1.7:8766/mcp", "https://example.invalid/mcp"],
  );
  assert.throws(() => endpoint("https://example.invalid/v1?token=x"));
  assert.throws(() => endpoint("http://192.168.1.7:11434/v1"));
  assert.equal(endpoint("http://127.0.0.1:11434").local, true);
  const a = {
    provider: "openai",
    model: "m",
    url: "https://example.invalid/v1",
  };
  assert.notEqual(approvalKey(a), approvalKey({ ...a, url: a.url + "/other" }));
  assert.equal(approvalKey(a), approvalKey({ ...a, url: a.url + "/" }));
});

test("sessionsFor keeps multiple sessionless records distinct by material_id", () => {
  const s1 = {
    session_id: "",
    agent: "agent:2",
    material_id: "m1",
    first_user_preview: "第一条独立记录",
  };
  const s2 = {
    session_id: "",
    agent: "agent:2",
    material_id: "m2",
    latest_user_preview: "第二条独立记录",
  };
  const s1Dup = {
    session_id: "",
    agent: "agent:2",
    material_id: "m1",
    first_user_preview: "重复的第一条",
  };
  const result = sessionsFor([s1, s2, s1Dup], "");
  assert.equal(result.length, 2);
  assert.equal(sessionTitle(result[0]), "第一条独立记录");
  assert.equal(sessionTitle(result[1]), "第二条独立记录");
  assert.equal(sessionTitle({ session_id: "", agent: "agent:2" }), "独立记录");
  assert.equal(sessionsFor([s1, s2], "agent:2").length, 2);
  assert.equal(sessionsFor([s1, s2], "agent:3").length, 0);
});

test("sourceLabel maps agent IDs to friendly names and disambiguates duplicates", () => {
  const mkToken = (id: number, name: string, client = name, display_name = name) => ({
    id,
    name,
    client,
    display_name,
    scopes: ["memory:read"],
    revoked_at: null,
    via: "admin-api",
    created_at: "",
    allowed_sources: null,
  });
  const tokens = [
    mkToken(2, "codex-work", "codex", "Codex"),
    mkToken(3, "codex-home", "codex", "Codex"),
    mkToken(4, "muse-bot", "muse", "Muse"),
    mkToken(5, "Android-6e4236ac", "mobile", "小米 17u"),
    mkToken(6, "Android-empty", "mobile", ""),
  ];
  assert.equal(sourceLabel("agent:2", tokens), "Codex (#2)");
  assert.equal(sourceLabel("agent:3", tokens), "Codex (#3)");
  assert.equal(sourceLabel("agent:4", tokens), "Muse");
  assert.equal(sourceLabel("Android-6e4236ac", tokens), "小米 17u");
  assert.equal(sourceLabel("Android-empty", tokens), "Android-empty");
  assert.equal(sourceLabel("agent:99", tokens), "客户端 #99");
  assert.equal(sourceLabel("local", tokens), "本机");
  assert.equal(sourceLabel("owner", tokens), "本人");
  assert.equal(sourceLabel("mic", tokens), "录音");
  assert.equal(sourceLabel("remote:instB:mic", tokens), "远端 · 录音");
  assert.equal(sourceLabel("remote:instB:agent:7", tokens), "远端 · 客户端 #7");
  assert.equal(sourceLabel("", tokens), "");
});

test("isLocalHubTarget hides local Agent route on mobile and non-loopback remote hubs", () => {
  assert.equal(isLocalHubTarget({ mode: "local", baseUrl: "http://127.0.0.1:8766" }, false), true);
  assert.equal(isLocalHubTarget({ mode: "remote", baseUrl: "http://localhost:8766" }, false), true);
  assert.equal(isLocalHubTarget({ mode: "remote", baseUrl: "http://192.168.31.146:18766" }, false), false);
  assert.equal(isLocalHubTarget({ mode: "remote", baseUrl: "https://hub.tail000000.ts.net" }, false), false);
  assert.equal(isLocalHubTarget({ mode: "local", baseUrl: "http://127.0.0.1:18766" }, true), false);
  assert.equal(isLocalHubTarget({ mode: "remote", baseUrl: "https://hub.tail000000.ts.net" }, true), false);
});

test("sceneLabel maps known scene codes and Chinese labels", () => {
  assert.equal(sceneLabel("work"), "工作交流");
  assert.equal(sceneLabel("meeting"), "会议");
  assert.equal(sceneLabel("chat"), "闲聊");
  assert.equal(sceneLabel("family"), "家庭");
  assert.equal(sceneLabel("dispute"), "争论");
  assert.equal(sceneLabel("会议"), "会议");
  assert.equal(sceneLabel("unknown"), "");
  assert.equal(sceneLabel(undefined), "");
});

test("formatLocalTime formats valid ISO timestamps cleanly in local time", () => {
  const now = new Date(2026, 11, 25, 16, 0, 0);
  const sameDay = new Date(2026, 11, 25, 9, 5, 0).toISOString();
  const sameYear = new Date(2026, 4, 3, 14, 30, 0).toISOString();
  const otherYear = new Date(2024, 1, 8, 7, 15, 0).toISOString();
  assert.equal(formatLocalTime(sameDay, { now }), "今天 09:05");
  assert.equal(formatLocalTime(sameDay, { now, compact: true }), "09:05");
  assert.equal(formatLocalTime(sameYear, { now }), "05-03 14:30");
  assert.equal(formatLocalTime(otherYear, { now }), "2024-02-08 07:15");
  assert.equal(formatLocalTime("", { now }), "");
  assert.equal(formatLocalTime(null, { now }), "");
  assert.equal(formatLocalTime("not-a-date", { now }), "not-a-date");
});

test("todoTags distinguishes same-title todos across different projects and sources", () => {
  const projects = [
    {
      id: "demo",
      display_name: "隔离项目",
      status: "active",
      manual_notes: "",
      manual_override: false,
      bindings: [],
      created_at: "",
      updated_at: "",
    },
    {
      id: "album",
      display_name: "相册",
      status: "active",
      manual_notes: "",
      manual_override: false,
      bindings: [],
      created_at: "",
      updated_at: "",
    },
  ];
  const tokens = [
    {
      id: 2,
      name: "codex",
      client: "codex",
      display_name: "Codex",
      scopes: [],
      revoked_at: null,
      via: "",
      created_at: "",
      allowed_sources: null,
    },
  ];
  const globalTodo = { id: "t1", title: "更新文档", status: "open", source: "local" };
  const demoTodo = { id: "t2", title: "更新文档", status: "open", project_id: "demo", source: "agent:2" };
  const albumTodo = { id: "t3", title: "更新文档", status: "open", project_id: "album", source: "local" };
  const unregTodo = { id: "t4", title: "更新文档", status: "open", project_id: "unreg", source: "local" };
  assert.deepEqual(todoTags(globalTodo, projects, tokens), ["全局"]);
  assert.deepEqual(todoTags(demoTodo, projects, tokens), ["隔离项目", "Codex"]);
  assert.deepEqual(todoTags(albumTodo, projects, tokens), ["相册"]);
  assert.deepEqual(todoTags(unregTodo, projects, tokens), ["unreg"]);
});

test("llmBadge distinguishes saved/env/unconsented/disabled/unset/corrupt accurately", () => {
  const base = {
    configured: false,
    enabled: false,
    state: "unset",
    provider: "",
    model: "",
    base_url: "",
    is_local: false,
    requires_consent: false,
    consent: false,
    has_api_key: false,
    used_by: [],
    error: null,
  };
  assert.deepEqual(
    llmBadge({
      ...base,
      state: "saved",
      configured: true,
      enabled: true,
      is_local: true,
    }),
    { text: "已启用（本机处理）", tone: "is-active" },
  );
  assert.deepEqual(
    llmBadge({
      ...base,
      state: "saved",
      configured: true,
      enabled: true,
      is_local: false,
      requires_consent: true,
      consent: true,
    }),
    { text: "已启用（外部云端处理）", tone: "is-active" },
  );
  assert.deepEqual(
    llmBadge({
      ...base,
      state: "env",
      configured: true,
      enabled: false,
      is_local: false,
      requires_consent: true,
      consent: false,
      error: "missing consent",
    }),
    { text: "待外发授权", tone: "is-warn" },
  );
  assert.deepEqual(
    llmBadge({
      ...base,
      state: "env",
      configured: true,
      enabled: false,
      is_local: true,
      error: "invalid model",
    }),
    { text: "未生效", tone: "is-warn" },
  );
  assert.deepEqual(
    llmBadge({ ...base, state: "env", configured: false, enabled: false }),
    { text: "未配置", tone: "is-off" },
  );
  assert.deepEqual(llmBadge({ ...base, state: "disabled" }), {
    text: "已停用",
    tone: "is-off",
  });
  assert.deepEqual(llmBadge({ ...base, state: "unset" }), {
    text: "未配置",
    tone: "is-off",
  });
  assert.deepEqual(
    llmBadge({ ...base, state: "corrupt", error: "bad json" }),
    { text: "配置异常", tone: "is-warn" },
  );
});

test("permission presets, scope composition, and onboardingPrompt avoid secrets", () => {
  assert.equal(detectPreset(["memory:write", "commitments:write"]), "upload");
  assert.equal(
    detectPreset(["memory:read", "transcript:read", "commitments:read"]),
    "custom",
  );
  assert.equal(
    detectPreset([
      "memory:read",
      "memory:write",
      "transcript:read",
      "commitments:read",
      "commitments:write",
    ]),
    "custom",
  );
  assert.equal(detectPreset(["admin"]), "custom");
  assert.equal(detectPreset(["memory:read"]), "custom");

  // admin strips project:* scopes to satisfy Rust valid_grant
  assert.deepEqual(composeTokenScopes(["admin"], ["p1", "p2"]), ["admin"]);
  assert.deepEqual(composeTokenScopes(["memory:read"], ["p1", "p1", "p2"]), [
    "memory:read",
    "project:p1",
    "project:p2",
  ]);
  assert.deepEqual(splitTokenScopes(["memory:read", "project:demo"]), {
    baseScopes: ["memory:read"],
    projectIds: ["demo"],
    isAdmin: false,
  });

  const mcpPrompt = onboardingPrompt({
    name: "codex-work",
    clientLabel: "Codex",
    isSkill: false,
    url: "http://127.0.0.1:8765/mcp",
  });
  assert.ok(mcpPrompt.includes("<MEMOBATON_TOKEN>"));
  assert.ok(mcpPrompt.includes("get_my_permissions"));
  assert.ok(!mcpPrompt.includes("known_policy_version"), "must remove routine second policy check");
  assert.ok(mcpPrompt.includes("_memobaton_update"));
  assert.ok(mcpPrompt.includes("403"));
  assert.ok(mcpPrompt.includes("turn.user"));
  assert.ok(mcpPrompt.includes("turn.reply"));
  assert.ok(mcpPrompt.includes("MemoBaton"));

  const skillPrompt = onboardingPrompt({
    name: "skill-agent",
    clientLabel: "Skill",
    isSkill: true,
    url: "http://127.0.0.1:8765/api/skill",
  });
  assert.ok(skillPrompt.includes("<MEMOBATON_TOKEN>"));
  assert.ok(skillPrompt.includes("/tools/get_my_permissions"));
  assert.ok(!skillPrompt.includes("known_policy_version"), "must remove routine second policy check");
  assert.ok(!skillPrompt.includes("上报一条测试对话"), "must remove test dialogue write requirement");
});

test("describeTokenVisibility matches P0 fail-closed non_project_visibility contract", () => {
  assert.equal(
    describeTokenVisibility({ scopes: ["owner"] }).kind,
    "owner_all",
  );
  assert.equal(
    describeTokenVisibility({ scopes: ["admin"] }).kind,
    "owner_all",
  );
  assert.equal(
    describeTokenVisibility({ scopes: ["memory:write"] }).kind,
    "none",
  );
  // Clearing all projects WITHOUT memory:cross_source MUST stay own_only!
  const ownOnly = describeTokenVisibility({
    scopes: ["memory:read", "transcript:read"],
    allowedSources: null,
  });
  assert.equal(ownOnly.kind, "own_only");
  assert.ok(ownOnly.title.includes("仅本人非项目对话"));

  // With projects checked, still own_only non-project
  const projOnly = describeTokenVisibility({
    scopes: ["memory:read", "project:demo"],
    allowedSources: null,
    tokenId: 2,
  });
  assert.equal(projOnly.kind, "projects_and_own");

  // Projects + allowed_sources excluding self -> none for non-project
  assert.equal(
    describeTokenVisibility({
      scopes: ["memory:read", "project:demo"],
      allowedSources: ["agent:9"],
      tokenId: 2,
    }).kind,
    "none",
  );

  // Explicit cross-source scope without allowed_sources -> cross_source
  assert.equal(
    describeTokenVisibility({
      scopes: ["memory:read", CROSS_SOURCE_SCOPE],
      allowedSources: null,
    }).kind,
    "cross_source",
  );

  // Explicit allowed_sources WITH memory:cross_source containing other source -> allowed_sources
  const crossAllowed = describeTokenVisibility({
    scopes: ["memory:read", CROSS_SOURCE_SCOPE],
    allowedSources: ["agent:2", "mic"],
    tokenId: 2,
  });
  assert.equal(crossAllowed.kind, "allowed_sources");
  assert.equal(crossAllowed.tone, "is-warn");
  assert.ok(crossAllowed.title.includes("跨来源"));

  // Explicit allowed_sources WITHOUT memory:cross_source only narrows scope -> own_only
  const narrowedWithSelf = describeTokenVisibility({
    scopes: ["memory:read"],
    allowedSources: ["agent:2", "mic"],
    tokenId: 2,
  });
  assert.equal(narrowedWithSelf.kind, "own_only");
  assert.equal(narrowedWithSelf.tone, "is-off");
  assert.ok(narrowedWithSelf.title.includes("仅收窄范围"));

  // Explicit allowed_sources WITHOUT memory:cross_source excluding self -> none
  const narrowedExcludesSelf = describeTokenVisibility({
    scopes: ["memory:read"],
    allowedSources: ["mic"],
    tokenId: 2,
  });
  assert.equal(narrowedExcludesSelf.kind, "none");
  assert.equal(narrowedExcludesSelf.tone, "is-warn");
  assert.ok(narrowedExcludesSelf.title.includes("不含本人"));

  // Explicit allowed_sources containing ONLY self -> own_only
  assert.equal(
    describeTokenVisibility({
      scopes: ["memory:read"],
      allowedSources: ["agent:2"],
      tokenId: 2,
    }).kind,
    "own_only",
  );

  // Explicit empty allowed_sources -> none
  assert.equal(
    describeTokenVisibility({
      scopes: ["memory:read"],
      allowedSources: [],
    }).kind,
    "none",
  );

  // Medium #3a: transcript:read alone does NOT grant memory or non-project read
  assert.equal(
    describeTokenVisibility({
      scopes: ["transcript:read"],
      allowedSources: null,
    }).kind,
    "none",
  );
  assert.equal(
    describeTokenVisibility({
      scopes: ["transcript:read", CROSS_SOURCE_SCOPE],
      allowedSources: null,
    }).kind,
    "none",
  );

  assert.deepEqual(parseAllowedSources(" agent:2, mic ,agent:2 "), ["agent:2", "mic"]);
  assert.equal(parseAllowedSources("   "), null);
  assert.equal(formatAllowedSources(["agent:2", "mic"]), "agent:2, mic");
  assert.equal(formatAllowedSources(null), "");
  // Medium #3b: deny-all checkbox preserves [] instead of widening to null
  assert.deepEqual(resolveAllowedSourcesDraft("", true), []);
  assert.equal(resolveAllowedSourcesDraft("", false), null);
  assert.deepEqual(resolveAllowedSourcesDraft("agent:2, mic", false), ["agent:2", "mic"]);
});

test("normalizeResourcePacks matches live Rust ResourcesReport array shapes", () => {
  const normalized = normalizeResourcePacks({
    packs: [
      { id: "semantic", version: "1.0.0", kind: "embedding", engine: "onnx", size_bytes: 2048 },
      { id: "semantic", version: "2.0.0", kind: "embedding", engine: "onnx", size_bytes: 4096 },
      { id: "asr", version: "0.9.0", kind: "asr", engine: "sherpa", size_bytes: 8192 },
    ],
    pointers: [
      { id: "semantic", active_version: "2.0.0", previous_version: "1.0.0", updated_at: "2026-12-25T10:00:00Z" },
      { id: "asr", active_version: null, previous_version: null, updated_at: "2026-12-25T10:00:00Z" },
    ],
    refs: [
      { resource_id: "asr", version: "0.9.0", consumer_id: "transcription", created_at: "2026-12-25T10:00:00Z" },
    ],
  });

  assert.equal(normalized.length, 2);
  const sem = normalized.find((p) => p.id === "semantic")!;
  assert.equal(sem.active_version, "2.0.0");
  assert.equal(sem.previous_version, "1.0.0");
  assert.equal(sem.ready, true);
  const v1 = sem.versions!.find((v) => v.version === "1.0.0")!;
  const v2 = sem.versions!.find((v) => v.version === "2.0.0")!;
  assert.equal(v2.active, true);
  assert.equal(v2.in_use, true);
  assert.equal(v1.previous, true);
  assert.equal(v1.in_use, false);

  const asr = normalized.find((p) => p.id === "asr")!;
  assert.equal(asr.active_version, null);
  assert.equal(asr.ready, false);
  const asrV = asr.versions!.find((v) => v.version === "0.9.0")!;
  assert.equal(asrV.active, false);
  assert.equal(asrV.in_use, true);
});

test("offline QR encoder produces valid ISO 18004 structure without external deps", () => {
  const matrix = encodeQrMatrix("https://memophin.example.com/#pair=AbCdEf0123456789_xyz");
  const n = matrix.length;
  assert.ok(n >= 29 && n <= 57);
  // Finder corners & dark module
  assert.equal(matrix[0][0], true);
  assert.equal(matrix[0][6], true);
  assert.equal(matrix[1][1], false);
  assert.equal(matrix[2][2], true);
  assert.equal(matrix[0][n - 1], true);
  assert.equal(matrix[n - 1][0], true);
  assert.equal(matrix[n - 8][8], true);

  const svg = qrSvgPath(matrix, 4);
  assert.equal(svg.viewBoxSize, n + 8);
  assert.ok(svg.path.startsWith("M"));
  assert.throws(() => encodeQrMatrix("x".repeat(300)));
});

test("groupByLocalDay sorts newest day first and oldest item on top within each day", () => {
  const now = new Date(2026, 11, 25, 20, 0, 0);
  const items = [
    { id: "d1-late", time: new Date(2026, 11, 24, 18, 0, 0).toISOString() },
    { id: "d2-late", time: new Date(2026, 11, 25, 16, 0, 0).toISOString() },
    { id: "d2-early", time: new Date(2026, 11, 25, 9, 0, 0).toISOString() },
  ];
  const groups = groupByLocalDay(items, now);
  assert.equal(groups.length, 2);
  assert.equal(groups[0].label, "今天（12-25）");
  assert.deepEqual(
    groups[0].items.map((x) => x.id),
    ["d2-early", "d2-late"],
  );
  assert.deepEqual(
    groups[1].items.map((x) => x.id),
    ["d1-late"],
  );
});

test("pinned projects use memobaton key with legacy memophin fallback", () => {
  const mem = new Map<string, string>();
  const orig = globalThis.localStorage;
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (k: string) => (mem.has(k) ? mem.get(k)! : null),
      setItem: (k: string, v: string) => {
        mem.set(k, String(v));
      },
      removeItem: (k: string) => {
        mem.delete(k);
      },
    },
  });
  try {
    mem.set("memophin:pinned:inst-1", JSON.stringify(["proj-old"]));
    assert.deepEqual(loadPinnedProjects("inst-1"), ["proj-old"]);
    savePinnedProjects("inst-1", ["proj-new", "proj-new"]);
    assert.equal(mem.get("memobaton:pinned:inst-1"), '["proj-new"]');
    assert.deepEqual(loadPinnedProjects("inst-1"), ["proj-new"]);
  } finally {
    if (orig === undefined) {
      delete (globalThis as Record<string, unknown>).localStorage;
    } else {
      Object.defineProperty(globalThis, "localStorage", { configurable: true, value: orig });
    }
  }
});

test("guided-use and R12 helpers: segment ID, completed progress, session grouping, labels, target upsert", () => {
  assert.equal(parseSegmentNumericId("s:42"), 42);
  assert.equal(parseSegmentNumericId("108"), 108);
  assert.equal(parseSegmentNumericId(7), 7);
  assert.equal(parseSegmentNumericId("m:42"), null);
  assert.equal(parseSegmentNumericId("abc"), null);
  assert.equal(parseSegmentNumericId("0"), null);

  assert.equal(isCompletedProgressLine("[x] 完成登录"), true);
  assert.equal(isCompletedProgressLine("✓ 部署服务"), true);
  assert.equal(isCompletedProgressLine("已完成迁移"), true);
  assert.equal(
    isCompletedProgressLine("修复导出 bug。", [{ id: "t1", title: "修复导出 bug", status: "done" }]),
    true,
  );
  assert.equal(isCompletedProgressLine("继续优化首页"), false);

  const now = new Date("2026-12-25T12:00:00Z");
  const grouped = groupProjectSessions(
    [
      { session_id: "cron-1", agent: "agent:1", title: "[定时任务] 每日汇总 2026-12-25", occurred_at: "2026-12-25T08:00:00Z" },
      { session_id: "cron-2", agent: "agent:1", title: "[定时任务] 每日汇总 2026-12-24", occurred_at: "2026-12-24T08:00:00Z" },
      { session_id: "s-now", agent: "agent:1", title: "最近开发", occurred_at: "2026-12-24T12:00:00Z" },
      { session_id: "s-old", agent: "agent:1", title: "上月讨论", occurred_at: "2026-11-10T12:00:00Z" },
    ],
    now,
  );
  assert.equal(grouped.recent.length, 1);
  assert.equal(grouped.scheduled.length, 1);
  assert.equal(grouped.scheduled[0].items.length, 2);
  assert.equal(grouped.historical.length, 1);
  assert.equal(grouped.historical[0].label, "2026-11");

  assert.equal(formatBytes(239_000_000), "228 MB");
  assert.equal(formatBytes(0), "—");
  assert.equal(modelSourceStatusLabel("reusable_local"), "检测到本地可复用");
  assert.equal(jobStatusLabel("needs_config"), "待配置下载源或本地模型");

  const nextTargets = upsertSavedTarget(
    [{ id: "a", label: "A", url: "http://127.0.0.1:18781/" }],
    { id: "b", label: "B", url: "http://127.0.0.1:18782" },
  );
  assert.equal(nextTargets.length, 2);
  assert.equal(nextTargets[0].id, "b");
  const deduped = upsertSavedTarget(nextTargets, { id: "a2", label: "A New", url: "http://127.0.0.1:18781" });
  assert.equal(deduped.length, 2);
  assert.equal(deduped[0].label, "A New");
});

test("home status summaries, organize model readiness, and R12 calendar day grouping", () => {
  assert.equal(isOrganizeModelReady(null), false);
  assert.equal(
    isOrganizeModelReady({
      configured: true,
      enabled: false,
      state: "disabled",
      provider: "openai",
      model: "gpt-4o-mini",
      base_url: "https://example.invalid/v1",
      is_local: false,
      requires_consent: true,
      consent: false,
      has_api_key: true,
      used_by: [],
      error: null,
    }),
    false,
  );
  assert.equal(
    isOrganizeModelReady({
      configured: true,
      enabled: true,
      state: "saved",
      provider: "ollama",
      model: "qwen2.5-local",
      base_url: "http://127.0.0.1:11434",
      is_local: true,
      requires_consent: false,
      consent: true,
      has_api_key: false,
      used_by: [],
      error: null,
    }),
    true,
  );

  // Voice status
  assert.equal(summarizeVoiceStatus(null).tone, "off");
  assert.equal(
    summarizeVoiceStatus({
      mic: { selected: true, enabled: true, installed: true, state: "standby" },
      transcription: { selected: true, enabled: true, installed: true, model_state: "downloading", state: "standby" },
    }).tone,
    "warn",
  );
  const installed = { selected: true, enabled: true, installed: true, state: "standby" };
  assert.equal(summarizeVoiceStatus({ mic: installed }).enabled, false);
  assert.equal(summarizeVoiceStatus({ transcription: installed }).detail, "转写可用，说话人区分待处理");
  const both = { transcription: installed, voiceprint: installed };
  assert.equal(summarizeVoiceStatus(both, true).ready, false);
  assert.equal(summarizeVoiceStatus(both, true).paused, true);
  assert.equal(summarizeVoiceStatus(both).tone, "ok");
  assert.deepEqual(speakerDisplay({speaker_label:"001"}), {name:"001", state:"自动识别"});
  assert.deepEqual(speakerDisplay({speaker_label:"甲", speaker_confirmed:true}), {name:"甲", state:"人工确认"});
  assert.deepEqual(speakerDisplay({speaker_label:null}), {name:"说话人待处理", state:""});
  assert.equal(
    summarizeVoiceStatus({
      mic: { selected: true, enabled: true, installed: true, state: "standby" },
      transcription: { selected: true, enabled: true, installed: true, model_state: "local_missing", state: "degraded" },
    }).tone,
    "warn",
  );

  // Organize status
  const readyLlm = {
    configured: true,
    enabled: true,
    state: "saved",
    provider: "ollama",
    model: "qwen2.5-local",
    base_url: "http://127.0.0.1:11434",
    is_local: true,
    requires_consent: false,
    consent: true,
    has_api_key: false,
    used_by: [],
    error: null,
  };
  assert.equal(summarizeOrganizeStatus(null, null).needsSetup, true);
  assert.equal(summarizeOrganizeStatus(null, null).detail, "未配置可用模型");
  assert.equal(
    summarizeOrganizeStatus(readyLlm, {
      auto_organize: false,
      item_wait_minutes: 10,
      voice_silence_secs: 30,
      audio_retention_days: 30,
      people_scope: { todos: true, voice_organize: true, watchlist: true },
    }).detail,
    "自动整理未开启",
  );
  assert.equal(
    summarizeOrganizeStatus(readyLlm, {
      auto_organize: true,
      item_wait_minutes: 10,
      voice_silence_secs: 30,
      audio_retention_days: 30,
      people_scope: { todos: true, voice_organize: true, watchlist: true },
    }).tone,
    "ok",
  );

  // Agent status excludes owner/console/desktop/android/recording-only tokens
  const baseTok = {
    client: "",
    via: "cli",
    created_at: "2026-12-01T00:00:00Z",
    display_name: "",
    allowed_sources: null,
  };
  const zeroAgents = summarizeAgentStatus([
    { ...baseTok, id: 1, name: "console", scopes: ["owner"], revoked_at: null },
    { ...baseTok, id: 2, name: "desktop-macos", scopes: ["recording:write"], revoked_at: null },
    { ...baseTok, id: 3, name: "old-codex", scopes: ["memory:read"], revoked_at: "2026-12-01T00:00:00Z" },
  ], [{ token_id: 1, authorized: true, connection_seen: true }, { token_id: 3, authorized: false, connection_seen: true }]);
  assert.equal(zeroAgents.count, 0);
  assert.equal(zeroAgents.needsSetup, true);
  assert.equal(zeroAgents.detail, "接入 Agent");

  const waiting = { ...baseTok, id: 4, name: "waiting", scopes: ["memory:read"], revoked_at: null };
  assert.equal(summarizeAgentStatus([waiting], [{ token_id: 4, authorized: true }]).needsSetup, true);
  assert.equal(summarizeAgentStatus([waiting], [{ token_id: 4, authorized: true, connection_seen: false }]).needsSetup, true);
  const activeAgents = summarizeAgentStatus(
    [
      { ...baseTok, id: 1, name: "console", scopes: ["owner"], revoked_at: null },
      { ...baseTok, id: 2, name: "Codex", scopes: ["memory:read", "memory:write"], revoked_at: null },
      { ...baseTok, id: 3, name: "Muse", scopes: ["memory:read"], revoked_at: null },
    ],
    [{ token_id: 2, authorized: true, connection_seen: true },
     { token_id: 3, authorized: true, observed: { last_connected: "2026-12-01T00:00:00Z" } }],
    4,
  );
  assert.equal(activeAgents.count, 2);
  assert.equal(activeAgents.tone, "ok");
  assert.equal(activeAgents.detail, "已接入 2 个 · 近24h 4 条");

  // Calendar day helpers
  const now = new Date(2026, 11, 26, 14, 0, 0);
  assert.equal(localDayKey("2026-12-26"), "2026-12-26");
  assert.equal(shortDayLabel("2026-12-26", now), "今天");
  assert.equal(shortDayLabel("2026-12-25", now), "昨天");
  assert.equal(shortDayLabel("2026-12-27", now), "明天");
  assert.equal(shortDayLabel("2026-12-20", now), "12/20");
  assert.equal(fullDayHeading("2026-12-26", now).short, "今天");
  assert.equal(localClockTime("2026-12-26"), "");
  assert.equal(localClockTime(new Date(2026, 11, 26, 9, 5, 0).toISOString()), "09:05");

  const groupedTodos = groupTodosByDay(
    [
      { id: "t1", title: "明天任务", status: "open", due: "2026-12-27" },
      { id: "t2", title: "今天任务", status: "open", due: new Date(2026, 11, 26, 10, 0).toISOString() },
      { id: "t3", title: "无日期任务", status: "open" },
    ],
    now,
  );
  assert.deepEqual(
    groupedTodos.map((g) => g.day),
    ["2026-12-26", "2026-12-27", "unscheduled"],
  );
});

test("sameLlmEndpoint normalizes scheme/host/default port/trailing slash and rejects mismatches", () => {
  assert.equal(
    sameLlmEndpoint("OpenAI", "https://API.Example.com:443/v1/", "openai", "https://api.example.com/v1"),
    true,
  );
  assert.equal(
    sameLlmEndpoint("ollama", "http://127.0.0.1:11434/", "ollama", "http://127.0.0.1:11434"),
    true,
  );
  assert.equal(
    sameLlmEndpoint("openai", "http://example.com:80/v1", "openai", "http://example.com/v1"),
    true,
  );
  assert.equal(
    sameLlmEndpoint("openai", "https://example.com/v1", "deepseek", "https://example.com/v1"),
    false,
  );
  assert.equal(
    sameLlmEndpoint("openai", "https://example.com:8443/v1", "openai", "https://example.com:443/v1"),
    false,
  );
  assert.equal(
    sameLlmEndpoint("openai", "https://a.example.com/v1", "openai", "https://b.example.com/v1"),
    false,
  );
  assert.equal(
    sameLlmEndpoint("openai", "https://example.com/V1", "openai", "https://example.com/v1"),
    false,
  );
  assert.equal(sameLlmEndpoint("", "https://example.com/v1", "openai", "https://example.com/v1"), false);
});

test("agent prompts use only the issued credential and the selected protocol", () => {
  const token = "fake+agent/private=123";
  const encoded = Buffer.from(token).toString("base64");
  for (const protocol of ["mcp", "stdio", "skill"]) {
    const url = "https://hub.example.invalid/" + (protocol === "skill" ? "api/skill" : "mcp");
    const params = {
      name: "example", clientLabel: "Demo", url, isSkill: protocol === "skill", stdio: protocol === "stdio",
      content: "fake-admin", deeplink: "app://setup/" + encoded,
    };
    const full = onboardingPrompt({ ...params, token });
    const manual = onboardingPrompt(params);
    assert.ok(full.includes((params.stdio ? "MEMOBATON_TOKEN=" : "Authorization: Bearer ") + token));
    assert.equal(full.split(token).length, 2);
    assert.ok(!full.includes("<MEMOBATON_TOKEN>"));
    assert.ok(manual.includes("<MEMOBATON_TOKEN>"));
    for (const value of [token, encoded, encodeURIComponent(token), "fake-admin"]) assert.ok(!manual.includes(value));
    for (const text of [full, manual]) {
      assert.ok(text.includes(url));
      assert.equal(text.includes("/tools/get_my_permissions"), params.isSkill);
      assert.equal(text.includes("Authorization: Bearer"), !params.stdio);
      assert.ok(!text.includes(encoded) && !text.includes("fake-admin"));
    }
  }
});
