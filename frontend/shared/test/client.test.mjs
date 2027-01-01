import test from "node:test";
import assert from "node:assert/strict";
import {
  acceptsClientPairing,
  matchesPreview,
  ApiError,
  BrowserStorageCredentialStore,
  classifyPluginState,
  FetchRequestAdapter,
  backendAddressKind,
  isAllowedTargetOrigin,
  MemoBatonClient,
  MemophinClient,
  MemoryCredentialStore,
  parsePairingLink,
  RequestGuard,
  StaleTargetResponseError,
  summarizePluginState,
  TargetScopedCache,
} from "../src/index.ts";

function createMapStorage() {
  const map = new Map();
  return {
    getItem(key) {
      return map.has(key) ? map.get(key) : null;
    },
    setItem(key, value) {
      map.set(key, String(value));
    },
    removeItem(key) {
      map.delete(key);
    },
    dump() {
      return Object.fromEntries(map.entries());
    },
  };
}

function jsonResponse(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

test("BrowserStorageCredentialStore scopes credentials per target with legacy fallback", () => {
  const session = createMapStorage();
  const local = createMapStorage();
  local.setItem("memophin-admin-token", "legacy_default_tok");
  local.setItem("memophin-admin-token:remote-c", "legacy_c_tok");

  const store = new BrowserStorageCredentialStore({ session, local });
  assert.equal(store.get("default"), "legacy_default_tok");
  assert.equal(store.get("remote-b"), "");
  assert.equal(store.get("remote-c"), "legacy_c_tok");

  store.set("default", "new_default_tok", { remember: true });
  assert.equal(store.get("default"), "new_default_tok");
  assert.equal(local.getItem("memobaton-admin-token"), "new_default_tok");

  store.set("remote-b", "tok_b", { remember: false });
  assert.equal(store.get("remote-b"), "tok_b");
  assert.equal(session.getItem("memobaton-admin-token:remote-b"), "tok_b");

  store.clear("remote-b");
  assert.equal(store.get("remote-b"), "");
  store.clear("remote-c");
  assert.equal(store.get("remote-c"), "");
  assert.equal(local.getItem("memophin-admin-token:remote-c"), null);
  store.clear("default");
  assert.equal(store.get("default"), "");
  assert.equal(local.getItem("memobaton-admin-token"), null);
  assert.equal(local.getItem("memophin-admin-token"), null);
});

test("FetchRequestAdapter enforces restricted target-origin checks", async () => {
  assert.equal(isAllowedTargetOrigin("http://127.0.0.1:18781", "/api/status"), true);
  assert.equal(
    isAllowedTargetOrigin("http://127.0.0.1:18781", "http://127.0.0.1:18781/api/status"),
    true,
  );
  assert.equal(
    isAllowedTargetOrigin("http://127.0.0.1:18781", "http://evil.example/api/status"),
    false,
  );
  assert.equal(isAllowedTargetOrigin("", "/api/status"), true);
  assert.equal(isAllowedTargetOrigin("", "https://evil.example/api/status"), false);

  const adapter = new FetchRequestAdapter({
    baseUrl: "http://127.0.0.1:18781",
    fetchImpl: async () => {
      throw new Error("should not be called");
    },
  });

  await assert.rejects(
    () => adapter.request({ method: "GET", path: "https://evil.example/leak" }),
    /origin does not match target/i,
  );
});

test("RequestGuard cancels superseded requests and marks old tokens stale", () => {
  const guard = new RequestGuard();
  const first = guard.next();
  assert.equal(first.isCurrent(), true);
  assert.equal(first.signal.aborted, false);

  const second = guard.next();
  assert.equal(first.isCurrent(), false);
  assert.equal(first.signal.aborted, true);
  assert.equal(second.isCurrent(), true);

  guard.abort();
  assert.equal(second.isCurrent(), false);
  assert.equal(second.signal.aborted, true);
});

test("A/B target switch aborts delayed A response and isolates TargetScopedCache", async () => {
  let resolveA;
  const abortedSignals = [];
  const targetA = {
    id: "backend-a",
    mode: "local",
    baseUrl: "http://127.0.0.1:18781",
    label: "Backend A",
    credentialRef: "backend-a",
    status: "online",
  };
  const targetB = {
    id: "backend-b",
    mode: "remote",
    baseUrl: "http://127.0.0.1:18782",
    label: "Backend B",
    credentialRef: "backend-b",
    status: "online",
  };

  const credentialStore = new MemoryCredentialStore({
    "backend-a": "tok_a",
    "backend-b": "tok_b",
  });
  const cache = new TargetScopedCache();

  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      const targetUrl = String(url);
      if (targetUrl.includes(":18781/api/memories")) {
        init?.signal?.addEventListener("abort", () => abortedSignals.push("A"));
        return new Promise((resolve) => {
          resolveA = () => resolve(jsonResponse(200, { items: [{ id: "from-a", text: "A" }] }));
        });
      }
      if (targetUrl.includes(":18782/api/memories")) {
        assert.equal(init?.headers?.Authorization, "Bearer tok_b");
        return Promise.resolve(jsonResponse(200, { items: [{ id: "from-b", text: "B" }] }));
      }
      throw new Error(`Unexpected URL: ${targetUrl}`);
    },
  });

  const client = new MemophinClient({
    target: targetA,
    requestAdapter: adapter,
    credentialStore,
    cache,
  });

  const pendingA = client.getMemories({ limit: 5 });
  const principalA = client.getCurrentPrincipalKey();

  // Switch to B before A resolves
  client.switchTarget(targetB);
  assert.deepEqual(abortedSignals, ["A"]);

  const principalB = client.getCurrentPrincipalKey();
  assert.notEqual(principalA, principalB);

  const resB = await client.getMemories({ limit: 5 });
  assert.deepEqual(resB.items, [{ id: "from-b", text: "B" }]);

  // Resolve delayed response from A — must be discarded and never pollute B's cache
  resolveA();
  await assert.rejects(() => pendingA, StaleTargetResponseError);

  assert.equal(cache.get("backend-a", principalA, "memories:?limit=5"), undefined);
  assert.deepEqual(cache.get("backend-b", principalB, "memories:?limit=5"), {
    items: [{ id: "from-b", text: "B" }],
  });

  // Explicit principal isolation within same target
  cache.set("backend-b", "tok_other", "memories:?limit=5", { items: [{ id: "other" }] });
  assert.deepEqual(cache.get("backend-b", principalB, "memories:?limit=5"), {
    items: [{ id: "from-b", text: "B" }],
  });
});

test("401 and 403 unauthorized write rejection triggers handler on 401 only", async () => {
  let unauthorizedCalls = 0;
  let statusToReturn = 401;

  const adapter = new FetchRequestAdapter({
    baseUrl: "http://127.0.0.1:18781",
    fetchImpl: async () => {
      if (statusToReturn === 401) {
        return jsonResponse(401, { code: "token_required", error: "Token required" });
      }
      return jsonResponse(403, { code: "forbidden", error: "Owner scope required" });
    },
  });

  const client = new MemophinClient({
    target: {
      id: "t1",
      mode: "remote",
      baseUrl: "http://127.0.0.1:18781",
      label: "Remote",
      credentialRef: "t1",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore(),
    onUnauthorized: () => {
      unauthorizedCalls += 1;
    },
  });

  await assert.rejects(
    () => client.enablePlugin("insights"),
    (err) => err instanceof ApiError && err.status === 401 && err.code === "token_required",
  );
  assert.equal(unauthorizedCalls, 1);

  statusToReturn = 403;
  await assert.rejects(
    () => client.disablePlugin("insights"),
    (err) => err instanceof ApiError && err.status === 403 && err.code === "forbidden",
  );
  assert.equal(unauthorizedCalls, 1);
});

test("plugin state helpers distinguish disabled, low_power_paused, running, error, and restart_required", () => {
  const disabled = { selected: false, enabled: false, installed: true, loaded: false, state: "off" };
  assert.equal(classifyPluginState(disabled, { lowPower: true }), "disabled");
  assert.equal(summarizePluginState(disabled, { lowPower: true }).lowPowerPaused, false);

  const paused = {
    selected: true,
    enabled: true,
    installed: true,
    loaded: true,
    worker: true,
    running_workers: 0,
    low_power_paused: true,
    state: "standby",
  };
  assert.equal(classifyPluginState(paused, { lowPower: true }), "low_power_paused");
  assert.equal(summarizePluginState(paused, { lowPower: true }).desiredEnabled, true);

  const running = {
    selected: true,
    enabled: true,
    installed: true,
    loaded: true,
    worker: true,
    running_workers: 1,
    low_power_paused: false,
    state: "running",
  };
  assert.equal(classifyPluginState(running), "running");

  const errored = {
    selected: true,
    enabled: true,
    installed: true,
    loaded: false,
    state: "error",
    last_error: "model load failed",
  };
  assert.equal(classifyPluginState(errored), "error");
  assert.equal(summarizePluginState(errored).lastError, "model load failed");

  const restartReq = {
    selected: true,
    enabled: true,
    installed: true,
    loaded: false,
    restart_required: true,
    state: "standby",
  };
  assert.equal(classifyPluginState(restartReq), "restart_required");
});

test("MemophinClient covers core endpoints, plugin lifecycle, search, and recording upload", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({ url: String(url), method: init?.method, headers: init?.headers, body: init?.body });
      const u = String(url);
      if (u.endsWith("/api/recordings") && init?.method === "POST") {
        return new Response(null, { status: 204 });
      }
      if (u.includes("/api/memories/search")) {
        return jsonResponse(200, { items: [{ id: "m1", text: "coffee" }] });
      }
      if (u.endsWith("/api/admin/plugins/insights/uninstall")) {
        return jsonResponse(200, { ok: true, plugin_id: "insights", action: "uninstall", dry_run: true });
      }
      if (u.endsWith("/api/admin/plugins/insights/update")) {
        return jsonResponse(200, { ok: true, plugin_id: "insights", action: "update", check_only: true, updated: false, available: false });
      }
      return jsonResponse(200, { ok: true });
    },
  });

  const client = new MemophinClient({
    target: {
      id: "local",
      mode: "local",
      baseUrl: "http://127.0.0.1:18781",
      label: "Local",
      credentialRef: "local",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ local: "tok_owner" }),
    langProvider: () => "zh-CN",
  });

  await client.getStatus();
  await client.getCoreStatus();
  await client.getPlugins();
  await client.getSettings();
  await client.getOrganizeQueue();
  await client.getRecordingStatus();
  await client.searchMemories("coffee", { limit: 10, source: "phone" });
  await client.uninstallPlugin("insights");
  await client.uninstallPlugin("insights", false);
  await client.updatePlugin("insights", { checkOnly: true });
  const upload = await client.uploadRecording(new Uint8Array([0, 0, 1, 0]), {
    recordingId: "0123456789abcdef01234567",
    recordedAtMs: 1735000000000,
    deviceNowMs: 1735000000100,
  });

  assert.deepEqual(upload, { ok: true, status: 204, idempotent: true });
  const uninstallCalls = calls.filter((c) => c.url.includes("/uninstall"));
  assert.equal(uninstallCalls.length, 2);
  assert.ok(uninstallCalls[0].url.endsWith("/api/admin/plugins/insights/uninstall"));
  assert.ok(!uninstallCalls[0].url.includes("?"));
  assert.equal(uninstallCalls[0].body, '{"dry_run":true}');
  assert.equal(uninstallCalls[0].headers["X-MemoBaton-Admin"], "1");
  assert.equal(uninstallCalls[1].body, '{"dry_run":false}');
  const updateCall = calls.find((c) => c.url.includes("/update"));
  assert.ok(updateCall.url.endsWith("/api/admin/plugins/insights/update"));
  assert.ok(!updateCall.url.includes("?"));
  assert.equal(updateCall.body, '{"check_only":true}');
  const searchCall = calls.find((c) => c.url.includes("/api/memories/search"));
  assert.match(searchCall.url, /q=coffee/);
  assert.match(searchCall.url, /source=phone/);
});

test("Round 3 admin/LLM/ask/organize/pairing methods use X-Memophin-Admin and guardTracked: false", async () => {
  const calls = [];
  let resolveMemories;
  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      const u = String(url);
      calls.push({ url: u, method: init?.method, headers: init?.headers, body: init?.body, signal: init?.signal });
      if (u.includes("/api/memories")) {
        return new Promise((resolve) => {
          resolveMemories = () => resolve(jsonResponse(200, { items: [{ id: "m1" }] }));
        });
      }
      if (u.endsWith("/api/admin/ask")) {
        return Promise.resolve(jsonResponse(200, {
          answer: "下午有评审会",
          sources: [{ id: "s1", kind: "segment", text: "下午三点评审", source: "mic", time: "2026-12-24T10:00:00Z" }],
          model: "gpt-4o-mini",
          used_llm: true,
        }));
      }
      if (u.endsWith("/api/admin/llm")) {
        return Promise.resolve(jsonResponse(200, {
          ok: true, configured: true, provider: "openai", model: "gpt-4o-mini", base_url: "https://api.openai.com/v1", has_api_key: true,
        }));
      }
      if (u.endsWith("/api/admin/llm/disable")) {
        return Promise.resolve(jsonResponse(200, {
          ok: true, configured: false, provider: "", model: "", base_url: "", has_api_key: false,
        }));
      }
      if (u.endsWith("/api/admin/llm/models")) {
        return Promise.resolve(jsonResponse(200, { models: ["test-model"] }));
      }
      if (u.endsWith("/api/admin/llm/test")) {
        return Promise.resolve(jsonResponse(200, { ok: true, reply: "pong", model: "gpt-4o-mini" }));
      }
      if (u.endsWith("/api/admin/organize")) {
        return Promise.resolve(jsonResponse(200, { ok: true, created_memories: 2, pending: 0, status: "idle" }));
      }
      if (u.endsWith("/api/admin/recorders/pair")) {
        return Promise.resolve(jsonResponse(200, { ok: true, name: "phone", token: "lk_test", scopes: ["transcript:write"] }));
      }
      return Promise.resolve(jsonResponse(200, { ok: true }));
    },
  });

  const cache = new TargetScopedCache();
  cache.set("t1", "p1", "memories:?limit=30", { items: [{ id: "cached-t1-p1" }] });
  cache.set("t1", "p2", "memories:?limit=30", { items: [{ id: "cached-t1-p2" }] });
  cache.set("t2", "p1", "memories:?limit=30", { items: [{ id: "cached-t2" }] });

  const client = new MemophinClient({
    target: {
      id: "t1",
      mode: "remote",
      runtime: "remote",
      baseUrl: "http://127.0.0.1:18799",
      label: "Remote",
      credentialRef: "t1",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ t1: "lk_owner" }),
    cache,
  });

  // Start a guarded background request and verify untracked Round 3 calls do NOT abort it
  const pendingMemories = client.getMemories({ limit: 30 });
  const askRes = await client.ask("今天有什么安排？", [{ role: "user", content: "嗨" }]);
  assert.equal(askRes.used_llm, true);
  assert.equal(askRes.sources.length, 1);

  const cfgRes = await client.configureLlm({
    provider: "openai",
    base_url: "https://api.openai.com/v1",
    model: "gpt-4o-mini",
    api_key: "sk-123",
    consent: true,
  });
  assert.equal(cfgRes.configured, true);

  const draft = { provider: "custom", base_url: "https://example.invalid/v1", api_key: "test-key", consent: true };
  assert.deepEqual(await client.listLlmModels(draft), { models: ["test-model"] });
  assert.deepEqual(JSON.parse(calls.at(-1).body), draft);
  assert.equal(calls.at(-1).url, "http://127.0.0.1:18799/api/admin/llm/models");
  const testRes = await client.testLlm({ model: "gpt-4o-mini" });
  assert.equal(testRes.reply, "pong");

  const orgRes = await client.triggerOrganize({ async: false });
  assert.equal(orgRes.created_memories, 2);

  const pairRes = await client.createRecordingPairingToken("phone");
  assert.deepEqual(pairRes.scopes, ["transcript:write"]);

  const disRes = await client.disableLlm();
  assert.equal(disRes.configured, false);

  resolveMemories();
  const memRes = await pendingMemories;
  assert.deepEqual(memRes.items, [{ id: "m1" }]);

  for (const suffix of [
    "/api/admin/ask",
    "/api/admin/llm",
    "/api/admin/llm/models",
    "/api/admin/llm/test",
    "/api/admin/organize",
    "/api/admin/recorders/pair",
    "/api/admin/llm/disable",
  ]) {
    const found = calls.find((c) => c.url.endsWith(suffix));
    assert.ok(found, `missing call to ${suffix}`);
    assert.equal(found.method, "POST");
    assert.equal(found.headers["X-MemoBaton-Admin"], "1");
    assert.equal(found.headers.Authorization, "Bearer lk_owner");
  }

  // invalidateTargetCache clears only t1 across all principals
  client.invalidateTargetCache("t1");
  assert.equal(cache.get("t1", "p1", "memories:?limit=30"), undefined);
  assert.equal(cache.get("t1", "p2", "memories:?limit=30"), undefined);
  assert.deepEqual(cache.get("t2", "p1", "memories:?limit=30"), { items: [{ id: "cached-t2" }] });
});

test("Round 4 createToken sends sources with X-Memophin-Admin: 1 and guardTracked: false", async () => {
  const calls = [];
  let resolveMemories;
  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      const u = String(url);
      calls.push({ url: u, method: init?.method, headers: init?.headers, body: init?.body });
      if (u.includes("/api/memories")) {
        return new Promise((resolve) => {
          resolveMemories = () =>
            resolve(
              jsonResponse(200, {
                items: [{ id: "m:1", kind: "summary", text: "p1", source: "mic", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
                has_more: true,
                offset: 0,
                next_offset: 20,
              }),
            );
        });
      }
      if (u.endsWith("/api/admin/tokens")) {
        return Promise.resolve(
          jsonResponse(200, {
            ok: true,
            name: "scoped-agent",
            token: "lk_scoped_test",
            scopes: ["memory:read", "transcript:read"],
          }),
        );
      }
      return Promise.resolve(jsonResponse(200, { ok: true }));
    },
  });

  const client = new MemophinClient({
    target: {
      id: "t1",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18799",
      label: "Rust",
      credentialRef: "t1",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ t1: "lk_owner" }),
  });

  // Guarded memories fetch stays alive while createToken runs with guardTracked: false
  const pendingMemories = client.getMemories({ limit: 20, offset: 0 });
  const tokRes = await client.createToken({
    name: "scoped-agent",
    scopes: ["memory:read", "transcript:read"],
    client: "agent",
    display_name: "Scoped Agent",
    sources: ["phone-mic", "desktop-mic"],
  });

  assert.equal(tokRes.ok, true);
  assert.equal(tokRes.name, "scoped-agent");
  const tokCall = calls.find((c) => c.url.endsWith("/api/admin/tokens"));
  assert.ok(tokCall);
  assert.equal(tokCall.method, "POST");
  assert.equal(tokCall.headers["X-MemoBaton-Admin"], "1");
  assert.equal(tokCall.headers.Authorization, "Bearer lk_owner");
  assert.deepEqual(JSON.parse(tokCall.body), {
    name: "scoped-agent",
    scopes: ["memory:read", "transcript:read"],
    client: "agent",
    display_name: "Scoped Agent",
    sources: ["phone-mic", "desktop-mic"],
  });

  resolveMemories();
  const memPage = await pendingMemories;
  assert.equal(memPage.has_more, true);
  assert.equal(memPage.offset, 0);
  assert.equal(memPage.next_offset, 20);
});

test("invalidateSession and same-target credential change abort & discard delayed Ask and GET responses", async () => {
  let resolveAskA;
  let resolveMemA;
  const aborted = [];
  const credentialStore = new MemoryCredentialStore({ t1: "lk_token_A" });
  const cache = new TargetScopedCache();

  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      const u = String(url);
      if (u.endsWith("/api/admin/ask") && init?.headers?.Authorization === "Bearer lk_token_A") {
        init?.signal?.addEventListener("abort", () => aborted.push("ask-A"));
        return new Promise((resolve) => {
          resolveAskA = () =>
            resolve(
              jsonResponse(200, {
                answer: "SECRET_FROM_A",
                sources: [{ id: "m:secret-a", kind: "summary", text: "SECRET_FROM_A", source: "mic" }],
                used_llm: true,
              }),
            );
        });
      }
      if (u.includes("/api/memories") && init?.headers?.Authorization === "Bearer lk_token_A") {
        init?.signal?.addEventListener("abort", () => aborted.push("mem-A"));
        return new Promise((resolve) => {
          resolveMemA = () =>
            resolve(jsonResponse(200, { items: [{ id: "m:a", text: "SECRET_MEM_A" }] }));
        });
      }
      if (u.endsWith("/api/admin/ask") && init?.headers?.Authorization === "Bearer lk_token_B") {
        return Promise.resolve(
          jsonResponse(200, { answer: "CLEAN_FROM_B", sources: [], used_llm: true }),
        );
      }
      return Promise.resolve(jsonResponse(200, { items: [{ id: "m:b", text: "CLEAN_MEM_B" }] }));
    },
  });

  const client = new MemophinClient({
    target: {
      id: "t1",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18799",
      label: "Same Target",
      credentialRef: "t1",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore,
    cache,
  });

  const pendingAskA = client.ask("question A");
  const pendingMemA = client.getMemories({ limit: 20, offset: 0 });
  const principalA = client.getCurrentPrincipalKey();

  // Switch credential on the SAME target and invalidate session
  client.invalidateSession();
  credentialStore.set("t1", "lk_token_B");
  const principalB = client.getCurrentPrincipalKey();
  assert.notEqual(principalA, principalB);
  assert.deepEqual(aborted.sort(), ["ask-A", "mem-A"]);

  const askB = await client.ask("question B");
  assert.equal(askB.answer, "CLEAN_FROM_B");

  // Resolve delayed responses from A — both must be rejected and never pollute cache
  resolveAskA();
  resolveMemA();
  await assert.rejects(() => pendingAskA, StaleTargetResponseError);
  await assert.rejects(() => pendingMemA, StaleTargetResponseError);
  assert.equal(cache.get("t1", principalA, "memories:?limit=20&offset=0"), undefined);
  assert.equal(cache.get("t1", principalB, "memories:?limit=20&offset=0"), undefined);
});

test("context access never forwards project messages through a redirect", async () => {
  const adapter = new FetchRequestAdapter({
    baseUrl: "http://127.0.0.1:18781",
    fetchImpl: async (url, init) => {
      assert.equal(init.redirect, "error");
      assert.equal(init.method, "POST");
      assert.equal(new URL(url).pathname, "/api/context/report");
      assert.equal(JSON.parse(init.body).project_id, "demo");
      return Response.json({ ok: true });
    },
  });
  await adapter.request({
    path: "/api/context/report", method: "POST", body: JSON.stringify({ project_id: "demo" }),
  });
});

test("Wave 2 projects, todos, memories CRUD, and hybrid search encode queries and enforce admin headers", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        headers: init?.headers ?? {},
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      return jsonResponse(200, { ok: true, items: [], search_mode: "hybrid" });
    },
  });

  const client = new MemophinClient({
    target: {
      id: "rust-local",
      mode: "local",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18781",
      label: "Rust Local",
      credentialRef: "rust-local",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ "rust-local": "tok_owner" }),
  });

  await client.listProjects({ include_merged: false });
  await client.createProject({ id: "album/v1", display_name: "Album", repo: "git@github.com:u/album.git" });
  await client.getProject("album/v1", { recent_limit: 20 });
  await client.updateProject("album/v1", { display_name: "Album Next", manual_notes: "keep raw" });
  await client.addProjectBinding("album/v1", { kind: "workspace", value: "/repo/album", device_id: "mac-1", manual: true });
  await client.removeProjectBinding("album/v1", 7);
  await client.resolveProject({ repo: "https://github.com/u/album.git", device_id: "mac-1" });
  await client.mergeProjects({ source_project_id: "old", target_project_id: "album/v1" });
  await client.undoProjectMerge(3);
  await client.getProjectTurns("album/v1", {
    limit: 10,
    cursor: "m-2",
    order: "desc",
    agent: "codex",
    session_id: "s-1",
    since: "2026-12-01T00:00:00Z",
    until: "2026-12-24T00:00:00Z",
    q: "local only",
  });
  await client.organizeProject("album/v1", { force_rebuild: true });

  await client.listTodos({ project_id: "album/v1", status: "open" });
  await client.createTodo({ title: "Ship UI", project_id: "album/v1", message_id: "msg-1" });
  await client.updateTodo("t-1", { status: "done", version: 2, project_id: "album/v1" });

  await client.getMemory(42);
  await client.updateMemory(42, { version: 1, reason: "fix typo", text: "corrected" });
  await client.deleteMemory(42, { reason: "duplicate" });
  await client.restoreMemory(42);
  await client.getMemoryHistory(42);
  await client.revertMemory(42, { edit_id: 9, version: 2, confirm: true });
  const search = await client.searchMemories("local only", { hybrid: true, limit: 5 });
  assert.equal(search.search_mode, "hybrid");

  const find = (method, pathPart) =>
    calls.find((c) => c.method === method && c.url.includes(pathPart));

  assert.match(find("GET", "/api/projects?").url, /include_merged=false/);
  assert.equal(find("POST", "/api/projects").headers["X-MemoBaton-Admin"], "1");
  assert.ok(find("GET", "/api/projects/album%2Fv1?recent_limit=20"));
  assert.equal(find("PATCH", "/api/projects/album%2Fv1").headers["X-MemoBaton-Admin"], "1");
  assert.equal(find("POST", "/api/projects/album%2Fv1/bindings").headers["X-MemoBaton-Admin"], "1");
  assert.equal(find("DELETE", "/api/projects/album%2Fv1/bindings/7").headers["X-MemoBaton-Admin"], "1");
  assert.ok(find("POST", "/api/projects/resolve"));
  assert.equal(find("POST", "/api/projects/merge").headers["X-MemoBaton-Admin"], "1");
  assert.equal(find("POST", "/api/projects/merges/3/undo").headers["X-MemoBaton-Admin"], "1");
  const turnsUrl = new URL(find("GET", "/api/projects/album%2Fv1/turns").url);
  assert.equal(turnsUrl.searchParams.get("limit"), "10");
  assert.equal(turnsUrl.searchParams.get("order"), "desc");
  assert.equal(turnsUrl.searchParams.get("agent"), "codex");
  assert.equal(turnsUrl.searchParams.get("q"), "local only");
  assert.equal(find("POST", "/api/projects/album%2Fv1/organize").headers["X-MemoBaton-Admin"], "1");

  assert.match(find("GET", "/api/todos?").url, /project_id=album%2Fv1/);
  assert.equal(find("POST", "/api/todos").headers["X-MemoBaton-Admin"], "1");
  assert.equal(find("PATCH", "/api/todos/t-1").headers["X-MemoBaton-Admin"], "1");

  assert.equal(find("PATCH", "/api/memories/42").headers["X-MemoBaton-Admin"], "1");
  assert.equal(find("DELETE", "/api/memories/42").headers["X-MemoBaton-Admin"], "1");
  assert.equal(find("POST", "/api/memories/42/restore").headers["X-MemoBaton-Admin"], "1");
  assert.ok(find("GET", "/api/memories/42/history"));
  assert.equal(find("POST", "/api/memories/42/revert").headers["X-MemoBaton-Admin"], "1");
  assert.match(find("GET", "/api/memories/search?").url, /hybrid=true/);
});

test("Wave 2 admin ops, rules, connections, backups, sync, and extended context ops", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        headers: init?.headers ?? {},
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      if (calls.at(-1).body?.automatic) return jsonResponse(200, null);
      return jsonResponse(200, { ok: true, items: [], tokens: [] });
    },
  });

  const client = new MemophinClient({
    target: {
      id: "rust-admin",
      mode: "local",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18781",
      label: "Rust Admin",
      credentialRef: "rust-admin",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ "rust-admin": "tok_owner" }),
  });

  await client.setLowPower(true);
  await client.getPluginConfig("semantic");
  await client.setPluginConfig("semantic", { min_score: 0.3, api_key: "sk-embed-test" });
  await client.setPluginConfig("semantic", { clear_api_key: true });
  await client.planPlugins({
    capability_id: "embedding",
    power_preference: "low_power",
    allow_remote_fallback: false,
    cloud_consent: false,
    preferred_components: ["semantic"],
  });
  await client.planComponents({
    capability_id: "asr",
    power_preference: "balanced",
    allow_remote_fallback: true,
    cloud_consent: true,
  });
  await client.reindexSemantic();
  await client.updateSettings({ require_token: true });

  await client.getRules({ history: true, limit: 5 });
  assert.equal(await client.checkAutomaticRuleUpdate(), null);
  assert.deepEqual(calls.at(-1).body, { automatic: {} });
  assert.equal(calls.at(-1).method, "POST");
  assert.match(calls.at(-1).url, /admin\/rules\/check$/);
  assert.equal(calls.at(-1).headers["X-MemoBaton-Admin"], "1");
  await client.checkOfficialRuleUpdate();
  assert.deepEqual(calls.at(-1).body, { official: {} });
  assert.match(calls.at(-1).url, /admin\/rules\/check$/);
  assert.equal(calls.at(-1).headers["X-MemoBaton-Admin"], "1");
  await client.checkRuleUpdate();
  assert.deepEqual(calls.at(-1).body, { configured: {} });
  assert.match(calls.at(-1).url, /admin\/rules\/check$/);
  assert.equal(calls.at(-1).headers["X-MemoBaton-Admin"], "1");
  const envelope = { payload:"{}",sha256:"test" };
  await client.checkRuleUpdate(envelope);
  assert.deepEqual(calls.at(-1).body, { file: envelope });
  await client.updateRules({ expected_version: 1, patch: { voice_summarize: "keep facts" }, reason: "tune" });
  await client.getHealth({ include_resolved: false });
  await client.respondHealth("alert-1", { version: 2, action: "snooze", snooze_minutes: 30 });
  await client.getAuditLog({ limit: 20, offset: 40 });
  await client.setListeningPaused(true, "meeting");
  await client.listDevices();
  await client.registerDevice({ name: "Pixel", kind: "phone", source_name: "pixel-mic" });
  await client.renameDevice("dev-1", "客厅麦克风");
  await client.removeDevice("dev-1");
  await client.getVoiceprintStatus();
  await client.forgetVoiceprint("alice");
  await client.listPendingVoiceprints({ include_resolved: true });
  await client.resolvePendingVoiceprint("vp-1", { action: "confirm", speaker_label: "我" });

  await client.listTokens();
  await client.revokeToken("old-agent");
  await client.updateToken(5, { scopes: ["memory:read"], allowed_sources: null, display_name: "Reader" });
  await client.rotateToken(5);
  await client.getConnectionOptions();
  await client.renderConnectionConfig({ client: "codex", transport: "http" });
  await client.getOAuthConsent("opaque-handle");
  assert.equal(calls.at(-1).method, "GET");
  assert.match(calls.at(-1).url, /oauth\/consent\/opaque-handle$/);
  await client.decideOAuthConsent("opaque-handle", "deny");
  assert.deepEqual(calls.at(-1).body, { action: "deny" });
  await client.registerOAuthClient({ token_id: 5, redirect_uri: "http://127.0.0.1:4321/callback" });
  await client.listOAuthClients();
  await client.deleteOAuthClient("oa-1");
  await client.getAgentPolicy();
  await client.saveAgentPolicy({ zh: "规则", en: "rules", sync_on_turn: true, schedule_times: ["09:00"] });
  await client.getAgentActivity();

  await client.listBackups();
  await client.createBackup();
  await client.verifyBackup({ filename: "memophin-backup-test.sqlite3" });

  await client.context("rename_project", { project_id: "a", display_name: "A2" });
  await client.context("delete_memory", { memory_id: 1, reason: "dup" });
  await client.context("pause_listening", { paused: true });
  await client.context("get_transcripts", { limit: 10 });

  const adminWritePaths = [
    ["POST", "/api/core/low_power"],
    ["PUT", "/api/admin/plugins/semantic/config"],
    ["POST", "/api/admin/plugins/plan"],
    ["POST", "/api/admin/semantic/reindex"],
    ["PUT", "/api/admin/settings"],
    ["PUT", "/api/admin/rules"],
    ["POST", "/api/admin/health/alert-1/respond"],
    ["POST", "/api/admin/listening/pause"],
    ["POST", "/api/admin/devices"],
    ["DELETE", "/api/admin/devices/dev-1"],
    ["PATCH", "/api/admin/devices/dev-1"],
    ["POST", "/api/admin/voiceprint/forget"],
    ["POST", "/api/admin/voiceprint/pending/vp-1"],
    ["POST", "/api/admin/tokens/revoke"],
    ["PATCH", "/api/admin/tokens/5"],
    ["POST", "/api/admin/tokens/5/rotate"],
    ["POST", "/api/admin/connections/config"],
    ["POST", "/api/admin/oauth/consent/opaque-handle"],
    ["POST", "/api/admin/oauth/clients"],
    ["DELETE", "/api/admin/oauth/clients/oa-1"],
    ["POST", "/api/admin/agents/policy"],
    ["POST", "/api/admin/backups/create"],
    ["POST", "/api/admin/backups/verify"],
  ];
  for (const [method, path] of adminWritePaths) {
    const found = calls.find((c) => c.method === method && c.url.endsWith(path));
    assert.ok(found, `missing ${method} ${path}`);
    assert.equal(found.headers["X-MemoBaton-Admin"], "1", `${method} ${path} missing X-MemoBaton-Admin`);
  }

  assert.match(calls.find((c) => c.url.includes("/api/admin/rules?")).url, /history=true/);
  assert.match(calls.find((c) => c.url.includes("/api/admin/rules?")).url, /limit=5/);
  assert.match(calls.find((c) => c.url.includes("/api/admin/health?")).url, /include_resolved=false/);
  assert.match(calls.find((c) => c.url.includes("/api/admin/audit?")).url, /offset=40/);
  assert.ok(calls.find((c) => c.url.endsWith("/api/context/rename_project")));
  assert.ok(calls.find((c) => c.url.endsWith("/api/context/delete_memory")));
  assert.ok(calls.find((c) => c.url.endsWith("/api/context/pause_listening")));
  assert.ok(calls.find((c) => c.url.endsWith("/api/context/get_transcripts")));
  const patchToken = calls.find((c) => c.method === "PATCH" && c.url.endsWith("/api/admin/tokens/5"));
  assert.equal(patchToken.body.allowed_sources, null);
  assert.equal(Object.prototype.hasOwnProperty.call(patchToken.body, "allowed_sources"), true);
  const planCalls = calls.filter((c) => c.method === "POST" && c.url.endsWith("/api/admin/plugins/plan"));
  assert.equal(planCalls.length, 2);
  assert.equal(planCalls[0].body.power_preference, "low_power");
  assert.equal(planCalls[0].body.allow_remote_fallback, false);
  assert.equal(planCalls[0].body.cloud_consent, false);
  assert.deepEqual(planCalls[0].body.preferred_components, ["semantic"]);
  assert.equal(planCalls[1].body.power_preference, "balanced");
  assert.equal(planCalls[1].body.cloud_consent, true);
  const oauthReg = calls.find((c) => c.method === "POST" && c.url.endsWith("/api/admin/oauth/clients"));
  assert.deepEqual(oauthReg.body, { token_id: 5, redirect_uri: "http://127.0.0.1:4321/callback" });
});

test("target switch rejects in-flight parallel Wave 2 reads with StaleTargetResponseError", async () => {
  let resolveProjectsA;
  let resolveHealthA;
  const aborted = [];
  const cache = new TargetScopedCache();
  const targetA = {
    id: "ta",
    mode: "local",
    runtime: "rust",
    baseUrl: "http://127.0.0.1:18781",
    label: "A",
    credentialRef: "ta",
    status: "online",
  };
  const targetB = {
    id: "tb",
    mode: "remote",
    runtime: "rust",
    baseUrl: "http://127.0.0.1:18782",
    label: "B",
    credentialRef: "tb",
    status: "online",
  };

  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      const u = String(url);
      if (u.includes(":18781/api/projects")) {
        init?.signal?.addEventListener("abort", () => aborted.push("projects-A"));
        return new Promise((resolve) => {
          resolveProjectsA = () => resolve(jsonResponse(200, { items: [{ id: "secret-a" }] }));
        });
      }
      if (u.includes(":18781/api/admin/health")) {
        init?.signal?.addEventListener("abort", () => aborted.push("health-A"));
        return new Promise((resolve) => {
          resolveHealthA = () => resolve(jsonResponse(200, { alerts: [], checks: {} }));
        });
      }
      if (u.includes(":18782/api/projects")) {
        return Promise.resolve(jsonResponse(200, { items: [{ id: "clean-b" }] }));
      }
      throw new Error(`Unexpected URL: ${u}`);
    },
  });

  const client = new MemophinClient({
    target: targetA,
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ ta: "tok_a", tb: "tok_b" }),
    cache,
  });

  // Both unguarded reads run concurrently without aborting each other
  const pendingProjects = client.listProjects();
  const pendingHealth = client.getHealth();
  const principalA = client.getCurrentPrincipalKey();

  client.switchTarget(targetB);
  assert.deepEqual(aborted.sort(), ["health-A", "projects-A"]);

  const resB = await client.listProjects();
  assert.deepEqual(resB.items, [{ id: "clean-b" }]);

  resolveProjectsA();
  resolveHealthA();
  await assert.rejects(() => pendingProjects, StaleTargetResponseError);
  await assert.rejects(() => pendingHealth, StaleTargetResponseError);
  assert.equal(cache.get("ta", principalA, "projects:"), undefined);
});

test("getProject passes agent/session_id and getProjectSessions queries /sessions", async () => {
  const seen = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: (url) => {
      seen.push(String(url));
      if (String(url).includes("/sessions")) {
        return Promise.resolve(jsonResponse(200, { items: [{ session_id: "S1", agent: "agent:2", turn_count: 3 }], has_more: false, next_cursor: null }));
      }
      return Promise.resolve(
        jsonResponse(200, {
          project: { id: "P1", display_name: "P1" },
          scope_context: { mode: "session", session_id: "S1", agent: "agent:2" },
          total_turns: 0,
          older_user_inputs: [],
          history_sample: { incomplete: false, backfill: null },
          progress: { open_todos: [], done_todos: [], total_todos: 0, recent_progress: [], completed: [], next: [], blockers: [] },
          recent_turns: [],
          has_more_turns: false,
          turns_cursor: null,
          organized_summary: null,
          summary_status: "project_summary_only",
          unorganized_turns: 2,
          handoff_mode: "raw_only",
        }),
      );
    },
  });
  const client = new MemophinClient({
    target: { id: "t1", mode: "local", runtime: "rust", baseUrl: "http://127.0.0.1:18781", label: "L", credentialRef: "t1", status: "online" },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ t1: "tok" }),
  });

  const detail = await client.getProject("P1", { recent_limit: 10, agent: "remote:instB:agent:2", session_id: "S1" });
  assert.equal(detail.scope_context?.mode, "session");
  assert.equal(detail.unorganized_turns, 2);
  assert.equal(detail.total_turns, 0);
  assert.deepEqual(detail.older_user_inputs, []);
  assert.equal(detail.history_sample.incomplete, false);
  const sessions = await client.getProjectSessions("P1", { session_id: "S1", limit: 20 });
  assert.equal(sessions.items.length, 1);
  assert.ok(seen[0].includes("session_id=S1"));
  assert.ok(seen[0].includes("agent=remote%3AinstB%3Aagent%3A2"));
  assert.ok(seen[1].includes("/api/projects/P1/sessions?"));
  assert.ok(seen[1].includes("session_id=S1"));
});

test("instance discovery is anonymous and pinned SDK calls carry the instance id", async () => {
  const seen = [];
  const target = {id:"one", baseUrl:"https://example.invalid", credentialRef:"key", mode:"remote"};
  const client = new MemophinClient({
    target, credentialStore:new MemoryCredentialStore({key:"fake"}),
    requestAdapter:new FetchRequestAdapter({fetchImpl:async (_,init)=>{
      seen.push(init);
      return jsonResponse(200,{instance_id:"backend-a"});
    }}),
  });
  const info=await client.getInstance();
  assert.equal(seen[0].credentials,"omit");
  assert.equal(new Headers(seen[0].headers).has("authorization"),false);
  client.switchTarget({...target,instanceId:info.instance_id});
  await client.revokeToken("example");
  assert.equal(new Headers(seen[1].headers).get("X-MemoBaton-Instance-Id"),"backend-a");
});

test("late authorization result cannot reappear after switching instance or principal", async () => {
  const target = {id:"a", baseUrl:"https://example.invalid",credentialRef:"key", mode:"remote"};
  const credentials = new MemoryCredentialStore({key:"one"});
  let release;
  const client = new MemophinClient({target,credentialStore:credentials,
    requestAdapter:new FetchRequestAdapter({fetchImpl:()=>new Promise(r=>{release=r})})});
  for(const change of [()=>client.switchTarget({...target,id:"b"}),()=>credentials.set("key","two")]){
    const old=client.listTokens();
    change();
    release(jsonResponse(200,{tokens:[{name:"Codex"}]}));
    await assert.rejects(old,StaleTargetResponseError);
  }
});

test("getLlmStatus sends target/instance headers and honors session/target cancellation", async () => {
  const seen = [];
  let release;
  const targetA = {
    id: "llm-a",
    mode: "remote",
    runtime: "rust",
    baseUrl: "http://127.0.0.1:18781",
    label: "A",
    credentialRef: "llm-a",
    instanceId: "inst-a",
    status: "online",
  };
  const targetB = { ...targetA, id: "llm-b", instanceId: "inst-b" };
  const credentials = new MemoryCredentialStore({ "llm-a": "tok_owner" });
  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      seen.push({ url: String(url), method: init?.method, headers: new Headers(init?.headers), signal: init?.signal });
      if (release) {
        return new Promise((resolve) => {
          release = resolve;
        });
      }
      return Promise.resolve(
        jsonResponse(200, {
          configured: true,
          enabled: true,
          state: "saved",
          provider: "ollama",
          model: "qwen2.5",
          base_url: "http://127.0.0.1:11434",
          is_local: true,
          requires_consent: false,
          consent: false,
          has_api_key: false,
          used_by: ["organize", "project_summary", "ask"],
          error: null,
        }),
      );
    },
  });
  const client = new MemophinClient({ target: targetA, requestAdapter: adapter, credentialStore: credentials });
  const status = await client.getLlmStatus();
  assert.equal(status.state, "saved");
  assert.equal(status.is_local, true);
  assert.equal(seen[0].method, "GET");
  assert.ok(seen[0].url.endsWith("/api/admin/llm"));
  assert.equal(seen[0].headers.get("Authorization"), "Bearer tok_owner");
  assert.equal(seen[0].headers.get("X-MemoBaton-Instance-Id"), "inst-a");

  // Pending getLlmStatus is aborted and rejected on switchTarget and invalidateSession
  let abortedCount = 0;
  for (const mode of ["switch", "invalidate"]) {
    let resolvePending;
    const loopClient = new MemophinClient({
      target: { ...targetA },
      credentialStore: credentials,
      requestAdapter: new FetchRequestAdapter({
        fetchImpl: (_url, init) => {
          init?.signal?.addEventListener("abort", () => {
            abortedCount += 1;
          });
          return new Promise((resolve) => {
            resolvePending = resolve;
          });
        },
      }),
    });
    const pending = loopClient.getLlmStatus();
    if (mode === "switch") loopClient.switchTarget(targetB);
    else loopClient.invalidateSession();
    resolvePending(jsonResponse(200, { configured: true, enabled: true, state: "saved" }));
    await assert.rejects(pending, StaleTargetResponseError);
  }
  assert.equal(abortedCount, 2);
});

test("Wave 2 transcription failures, retry, and updateTodo title/due use expected routes and headers", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        headers: new Headers(init?.headers),
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      if (String(url).includes("/failures")) {
        return jsonResponse(200, { items: [{ audio_id: 7, failed_at: "2026-12-25T00:00:00Z", stage: "asr" }] });
      }
      if (String(url).includes("/retry")) {
        return jsonResponse(200, { queued: true });
      }
      return jsonResponse(200, { ok: true, duplicate: false, todo: { id: "t1", title: "新标题", status: "open", version: 2 } });
    },
  });
  const client = new MemophinClient({
    target: {
      id: "w2",
      mode: "local",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18781",
      label: "Local",
      credentialRef: "w2",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ w2: "tok_owner" }),
  });

  const failures = await client.getTranscriptionFailures();
  assert.equal(failures.items.length, 1);
  assert.equal(failures.items[0].audio_id, 7);
  const retried = await client.retryTranscription(7);
  assert.equal(retried.queued, true);
  await client.updateTodo("t1", { version: 1, title: "新标题", due: null });

  assert.equal(calls[0].method, "GET");
  assert.ok(calls[0].url.endsWith("/api/admin/transcription/failures"));
  assert.equal(calls[1].method, "POST");
  assert.ok(calls[1].url.endsWith("/api/admin/transcription/7/retry"));
  assert.equal(calls[1].headers.get("X-MemoBaton-Admin"), "1");
  assert.equal(calls[2].method, "PATCH");
  assert.deepEqual(calls[2].body, { version: 1, title: "新标题", due: null });
});

test("parsePairingLink and pairing/resource SDK methods enforce secret-free headers and admin guards", async () => {
  const full = parsePairingLink("https://host.example/record#pair=secret_token_123456");
  assert.deepEqual(full, {
    baseUrl: "https://host.example",
    secret: "secret_token_123456",
    sanitizedUrl: "https://host.example/record",
  });
  const bare = parsePairingLink("#pair=secret_token_abcdef", "http://127.0.0.1:18766/");
  assert.equal(bare?.baseUrl, "http://127.0.0.1:18766");
  assert.equal(bare?.secret, "secret_token_abcdef");
  assert.equal(parsePairingLink("javascript:alert(1)#pair=secret_token_123"), null);
  assert.equal(parsePairingLink("https://u:p@host.example/#pair=secret_token_123"), null);
  assert.equal(parsePairingLink("https://host.example/#pair=short"), null);

  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        headers: new Headers(init?.headers),
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      return jsonResponse(200, { ok: true, valid: true, items: [] });
    },
  });
  const client = new MemophinClient({
    target: {
      id: "pair-test",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18790",
      label: "Test",
      credentialRef: "pair-test",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ "pair-test": "tok_owner" }),
  });

  await client.createPairingLink({ purpose: "mobile_client", name: "phone", ttl_secs: 600 });
  await client.listPairingLinks();
  await client.cancelPairingLink("pl-1");
  await client.previewPairingLink("one-time-secret-value");
  await client.claimPairingLink({ secret: "one-time-secret-value", expected_purpose: "mobile_client" });
  await client.listResources();
  await client.checkResource({ manifest: { id: "semantic", version: "1.0.0", sha256: "a".repeat(64) } });
  await client.installResource({ manifest: { id: "semantic", version: "1.0.0", sha256: "a".repeat(64) } });
  await client.rollbackResource("semantic");
  await client.deleteResource("semantic", "0.9.0");

  // preview/claim MUST NOT send bearer token or put secret in URL query
  const previewCall = calls.find((c) => c.url.endsWith("/api/pair/preview"));
  assert.ok(previewCall);
  assert.equal(previewCall.headers.get("X-MemoBaton-Pair-Secret"), "one-time-secret-value");
  assert.equal(previewCall.headers.get("Authorization"), null);
  assert.ok(!previewCall.url.includes("one-time-secret-value"));

  const claimCall = calls.find((c) => c.url.endsWith("/api/pair/claim"));
  assert.ok(claimCall);
  assert.equal(claimCall.headers.get("Authorization"), null);
  assert.equal(claimCall.body.expected_purpose, "mobile_client");

  // admin pairing & resource routes require X-MemoBaton-Admin: 1 on writes
  for (const suffix of [
    "/api/admin/pairing-links",
    "/api/admin/pairing-links/pl-1",
    "/api/admin/resources/check",
    "/api/admin/resources/install",
    "/api/admin/resources/semantic/rollback",
    "/api/admin/resources/semantic/0.9.0",
  ]) {
    const found = calls.find((c) => c.url.endsWith(suffix) && c.method !== "GET");
    assert.ok(found, `missing write call to ${suffix}`);
    assert.equal(found.headers.get("X-MemoBaton-Admin"), "1");
  }
});

test("concurrent read methods do not self-abort each other, yet switchTarget rejects stale responses", async () => {
  const resolvers = [];
  const aborted = [];
  const targetA = {
    id: "conc-a",
    mode: "local",
    runtime: "rust",
    baseUrl: "http://127.0.0.1:18781",
    label: "A",
    credentialRef: "conc-a",
    status: "online",
  };
  const targetB = { ...targetA, id: "conc-b", baseUrl: "http://127.0.0.1:18782", credentialRef: "conc-b" };
  const adapter = new FetchRequestAdapter({
    fetchImpl: (url, init) => {
      const u = String(url);
      init?.signal?.addEventListener("abort", () => aborted.push(u));
      if (u.includes(":18782")) {
        return Promise.resolve(jsonResponse(200, { ok: true, from: "b" }));
      }
      return new Promise((resolve) => {
        resolvers.push({ u, resolve: () => resolve(jsonResponse(200, { ok: true, url: u })) });
      });
    },
  });
  const client = new MemoBatonClient({
    target: targetA,
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ "conc-a": "ta", "conc-b": "tb" }),
  });
  assert.equal(MemoBatonClient, MemophinClient);

  const reads = [
    client.getStatus(),
    client.getCoreStatus(),
    client.getPlugins(),
    client.getSettings(),
    client.getOrganizeQueue(),
    client.getMemories({ limit: 5 }),
    client.searchMemories("hi"),
    client.getRecordingStatus(),
  ];
  assert.equal(aborted.length, 0, "concurrent reads must not abort each other");
  const searchReq = resolvers.find((r) => r.u.includes("/api/memories/search"));
  assert.match(searchReq.u, /hybrid=true/, "searchMemories defaults hybrid=true");
  resolvers.forEach((r) => r.resolve());
  const results = await Promise.all(reads);
  assert.equal(results.length, 8);
  assert.equal(aborted.length, 0);

  // Now switch target while reads are in flight
  resolvers.length = 0;
  const stale1 = client.getStatus();
  const stale2 = client.getMemories();
  client.switchTarget(targetB);
  assert.equal(aborted.length, 2);
  resolvers.forEach((r) => r.resolve());
  await assert.rejects(stale1, StaleTargetResponseError);
  await assert.rejects(stale2, StaleTargetResponseError);
  const resB = await client.getStatus();
  assert.equal(resB.from, "b");
});

test("parsePairingLink strips extra hash params and guards malformed percent escapes", () => {
  const extra = parsePairingLink("https://host.example/record#pair=secret_token_12345&foo=bar");
  assert.equal(extra?.secret, "secret_token_12345");
  const reordered = parsePairingLink("https://host.example/#foo=bar&pair=other_secret_98765");
  assert.equal(reordered?.secret, "other_secret_98765");
  assert.equal(parsePairingLink("https://host.example/#pair=bad%ZZescape12345"), null);
  assert.equal(parsePairingLink("https://host.example/#pair=%E0%A4%A_12345678"), null);
});

test("error/retry header reader accepts X-MemoBaton-* and falls back to X-Memophin-*", async () => {
  let mode = "new";
  const adapter = new FetchRequestAdapter({
    baseUrl: "http://127.0.0.1:18781",
    fetchImpl: async () => {
      const headers = new Headers({ "Content-Type": "application/json" });
      if (mode === "new") {
        headers.set("X-MemoBaton-Error", "new_code");
        headers.set("X-MemoBaton-Retry", "true");
      } else {
        headers.set("X-Memophin-Error", "legacy_code");
        headers.set("X-Memophin-Retry", "0");
      }
      return new Response(JSON.stringify({ error: "boom" }), { status: 503, headers });
    },
  });
  const client = new MemoBatonClient({
    target: { id: "hdr", mode: "local", baseUrl: "http://127.0.0.1:18781", label: "H", credentialRef: "hdr", status: "online" },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore(),
  });
  await assert.rejects(
    () => client.getStatus(),
    (err) => err instanceof ApiError && err.code === "new_code" && err.retry === true,
  );
  mode = "legacy";
  await assert.rejects(
    () => client.getStatus(),
    (err) => err instanceof ApiError && err.code === "legacy_code" && err.retry === false,
  );
});

test("guided-use client methods hit exact backend routes with X-MemoBaton-Admin", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        headers: new Headers(init?.headers),
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      return jsonResponse(200, { ok: true, items: [], jobs: [], models: [] });
    },
  });
  const client = new MemoBatonClient({
    target: { id: "g1", mode: "local", runtime: "rust", baseUrl: "http://127.0.0.1:18781", label: "G", credentialRef: "g1", status: "online" },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ g1: "tok_owner" }),
  });

  await client.getResourceCatalog("en");
  await client.prepareFeature({ feature: "recording" });
  await client.getResourceJobs();
  await client.enrollVoiceprint({ label: "我", recording_id: 9 });
  await client.retranscribeRecording(9, { provider: "cloud", cloud_consent: true, model: "whisper-1" });
  await client.editSegment(12, { text: "修正后的转写", reason: "手工修正" });
  await client.getGuidedSettings();
  await client.updateGuidedSettings({
    auto_organize: true,
    item_wait_minutes: 5,
    voice_silence_secs: 90,
    audio_retention_days: 30,
    people_scope: { todos: true, voice_organize: true, watchlist: false },
  });
  await client.getWatchlist(5);
  await client.dismissWatchlistItem("wl-1");
  await client.getNetworkStatus();
  await client.saveAdvertisedUrls(["https://memo.example.com"]);
  await client.configureFunnel({ enabled: true, public_access_consent: true });

  const expectCall = (method, pathSub) => {
    const found = calls.find((c) => c.method === method && c.url.includes(pathSub));
    assert.ok(found, `missing ${method} ${pathSub}`);
    if (method !== "GET") {
      assert.equal(found.headers.get("X-MemoBaton-Admin"), "1");
    }
    return found;
  };
  expectCall("GET", "/api/admin/resources/catalog?lang=en");
  expectCall("POST", "/api/admin/features/prepare");
  expectCall("GET", "/api/admin/resources/jobs");
  expectCall("POST", "/api/admin/voiceprint/enroll");
  expectCall("POST", "/api/recordings/9/retranscribe");
  expectCall("PATCH", "/api/segments/12");
  expectCall("GET", "/api/admin/guided-settings");
  assert.equal("voice_silence_secs" in expectCall("PUT", "/api/admin/guided-settings").body, false);
  expectCall("GET", "/api/admin/watchlist?limit=5");
  expectCall("POST", "/api/admin/watchlist/wl-1/dismiss");
  expectCall("GET", "/api/admin/network/status");
  expectCall("POST", "/api/admin/network/advertised");
  expectCall("POST", "/api/admin/network/funnel");
});

test("updateGuidedSettings includes voice_silence_secs when includeVoiceDelay is true", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        body: init?.body ? JSON.parse(String(init.body)) : undefined,
      });
      return jsonResponse(200, {});
    },
  });
  const client = new MemoBatonClient({
    target: { id: "g2", mode: "local", runtime: "rust", baseUrl: "http://127.0.0.1:18781", label: "G2", credentialRef: "g2", status: "online" },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ g2: "tok_owner" }),
  });

  await client.updateGuidedSettings(
    {
      auto_organize: true,
      item_wait_minutes: 5,
      voice_silence_secs: 240,
      audio_retention_days: 30,
      people_scope: { todos: true, voice_organize: true, watchlist: false },
    },
    { includeVoiceDelay: true },
  );

  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, "PUT");
  assert.ok(calls[0].url.includes("/api/admin/guided-settings"));
  assert.equal(calls[0].body.voice_silence_secs, 240);
});

test("prepareRecording calls POST /api/recordings/prepare without X-MemoBaton-Admin", async () => {
  const calls = [];
  const adapter = new FetchRequestAdapter({
    fetchImpl: async (url, init) => {
      calls.push({
        url: String(url),
        method: init?.method,
        headers: new Headers(init?.headers),
      });
      return jsonResponse(200, {
        ok: true,
        recording_ready: true,
        transcription_enabled: true,
        voiceprint_enabled: false,
        asr_ready: false,
        voiceprint_ready: false,
        preparing: true,
      });
    },
  });
  const client = new MemoBatonClient({
    target: {
      id: "rec-1",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18781",
      label: "Rec",
      credentialRef: "rec-1",
      instanceId: "inst-rec-1",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: new MemoryCredentialStore({ "rec-1": "tok_rec" }),
  });

  const res = await client.prepareRecording();
  assert.equal(res.ok, true);
  assert.equal(res.preparing, true);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].method, "POST");
  assert.ok(calls[0].url.endsWith("/api/recordings/prepare"));
  assert.equal(calls[0].headers.get("Authorization"), "Bearer tok_rec");
  assert.equal(calls[0].headers.get("X-MemoBaton-Instance-Id"), "inst-rec-1");
  assert.equal(calls[0].headers.get("X-MemoBaton-Admin"), null);
});

function voiceSampleClient(fetchImpl, options = {}) {
  return new MemoBatonClient({
    target: {
      id: "center",
      mode: "remote",
      runtime: "rust",
      baseUrl: "https://center.invalid",
      label: "Center",
      credentialRef: "center",
      instanceId: "inst-1",
      status: "online",
    },
    credentialStore: new MemoryCredentialStore({ center: "tok-sample" }),
    requestAdapter: new FetchRequestAdapter({ fetchImpl }),
    ...options,
  });
}

test("voice samples preserve PCM, target binding, pending metadata and explicit replacement", async () => {
  const pcm = new Uint8Array([0, 2, 4, 6]);
  const pending = { id: "vp/1?", source: "desk", duration_ms: 5000, device_kind: "desktop" };
  const receipt = { ok: true, source: pending.source, duration_ms: 5000, pending_id: pending.id };
  const calls = [];
  const client = voiceSampleClient(async (url, init) => {
    const path = new URL(url).pathname;
    const headers = new Headers(init.headers);
    assert.equal(init.redirect, "error");
    assert.equal(init.credentials, "omit");
    assert.equal(headers.get("Authorization"), "Bearer tok-sample");
    assert.equal(headers.get("X-MemoBaton-Instance-Id"), "inst-1");
    calls.push([path, init.method]);
    if (path === "/api/recordings/voice-sample") {
      assert.equal(headers.has("X-MemoBaton-Admin"), false);
      if (init.method === "GET") return jsonResponse(200, { sample_text: "读一段话" });
      assert.equal(headers.get("Content-Type"), "application/octet-stream");
      assert.deepEqual(init.body, pcm);
      return jsonResponse(200, receipt);
    }
    if (path.endsWith("/pending")) return jsonResponse(200, { items: [pending] });
    if (path.endsWith("/audio")) {
      assert.match(headers.get("Accept"), /audio\/wav/);
      return new Response(pcm, { headers: { "Content-Type": "audio/wav" } });
    }
    assert.equal(headers.get("X-MemoBaton-Admin"), "1");
    assert.deepEqual(JSON.parse(init.body), {
      action: "confirm", speaker_label: "测试", replace_profile_id: "old",
    });
    return jsonResponse(200, { ...pending, status: "confirmed" });
  });
  assert.equal((await client.getVoiceSampleText()).sample_text, "读一段话");
  assert.deepEqual(await client.uploadVoiceSample(pcm, "inst-1"), receipt);
  assert.deepEqual((await client.listPendingVoiceprints()).items, [pending]);
  const blob = await client.fetchPendingVoiceprintAudio(pending.id);
  assert.equal(blob.type, "audio/wav");
  assert.deepEqual(new Uint8Array(await blob.arrayBuffer()), pcm);
  await client.resolvePendingVoiceprint(pending.id, {
    action: "confirm", speaker_label: "测试", replace_profile_id: "old",
  });
  const profileAudio = await client.fetchVoiceprintProfileAudio("old/1?");
  assert.equal(profileAudio.type, "audio/wav");
  assert.deepEqual(new Uint8Array(await profileAudio.arrayBuffer()), pcm);
  assert.deepEqual(calls, [
    ["/api/recordings/voice-sample", "GET"],
    ["/api/recordings/voice-sample", "POST"],
    ["/api/admin/voiceprint/pending", "GET"],
    ["/api/admin/voiceprint/pending/vp%2F1%3F/audio", "GET"],
    ["/api/admin/voiceprint/pending/vp%2F1%3F", "POST"],
    ["/api/admin/voiceprint/profiles/old%2F1%3F/audio", "GET"],
  ]);
});

test("voice sample upload refuses changed instances before sending bytes and never auto-replays", async () => {
  let calls = 0;
  const client = voiceSampleClient(async () => {
    calls++;
    return jsonResponse(401, { code: "token_required" });
  }, { refreshToken: () => assert.fail("must not auto-replay") });
  const pcm = new Uint8Array([0, 0]);
  for (const id of ["", " ", "inst-2"]) {
    await assert.rejects(client.uploadVoiceSample(pcm, id), { code: "instance_mismatch" });
  }
  assert.equal(calls, 0);
  await assert.rejects(client.uploadVoiceSample(pcm, "inst-1"), { status: 401 });
  assert.equal(calls, 1);
  const invalid = voiceSampleClient(async () => jsonResponse(200, {}));
  await assert.rejects(invalid.getVoiceSampleText(), { code: "invalid_voice_sample_text" });
  await assert.rejects(invalid.uploadVoiceSample(pcm, "inst-1"), {
    code: "invalid_voice_sample_receipt", retry: false,
  });
});

test("voiceprint audio rejects denied, non-audio and stale body responses", async () => {
  const denied = voiceSampleClient(async () => jsonResponse(403, { code: "permission_denied" }));
  await assert.rejects(denied.fetchPendingVoiceprintAudio("vp"), {
    status: 403, code: "permission_denied",
  });
  await assert.rejects(denied.fetchVoiceprintProfileAudio("profile"), {
    status: 403, code: "permission_denied",
  });
  const wrong = voiceSampleClient(async () => jsonResponse(200, {}));
  await assert.rejects(wrong.fetchPendingVoiceprintAudio("vp"), { code: "invalid_audio_response" });
  for (const reason of ["target", "caller", "credentials"]) {
    const controller = new AbortController();
    const credentialStore = new MemoryCredentialStore({ center: "initial" });
    const client = voiceSampleClient(async () => ({
      ok: true,
      status: 200,
      headers: new Headers({ "Content-Type": "audio/wav" }),
      async blob() {
        if (reason === "target") client.switchTarget({ ...client.getTarget(), id: "other" });
        if (reason === "caller") controller.abort();
        if (reason === "credentials") credentialStore.set("center", "rotated");
        return new Blob(["private"]);
      },
    }), { credentialStore });
    await assert.rejects(
      client.fetchVoiceprintProfileAudio("vp", controller.signal),
      StaleTargetResponseError,
    );
  }
});

test("voice sample retries are bound to the capture ID", async () => {
  const id = "1234567890abcdef12345678";
  const client = voiceSampleClient(async (_, init) => {
    assert.equal(new Headers(init.headers).get("recording-id"), id);
    return jsonResponse(200, { ok: true, pending_id: "pending", source: "phone", duration_ms: 4000, recording_id: "other" });
  });
  await assert.rejects(client.uploadVoiceSample(new Uint8Array(0), "inst-1", undefined, id), { code: "invalid_voice_sample_receipt" });
});

test("speech recognition sends one explicit choice, without enabling capture", async () => {
  const requests = [];
  const client = voiceSampleClient(async (url, init) => {
    assert.equal(new Headers(init.headers).get("X-MemoBaton-Admin"), "1");
    requests.push([init.method, new URL(url).pathname, JSON.parse(init.body)]);
    return jsonResponse(200, { ok:true, ready:false, asr_ready:true, voiceprint_ready:false });
  });
  const result = await client.setSpeechRecognition(true);
  assert.equal(result.ready,false);
  assert.equal(result.asr_ready,true);
  await client.setSpeechRecognition(false);
  assert.deepEqual(requests, [
    ["POST", "/api/admin/features/prepare", {feature:"recording"}],
    ["POST", "/api/admin/plugins/transcription/disable", {}],
  ]);
});

test("recording transcript rejects ignored filters and preserves speaker labels", async () => {
  const items = [{audio_id:13, speaker_label:"说话人 1", speaker_confirmed:false},{audio_id:13, speaker_label:"007", speaker_confirmed:true}];
  const client = voiceSampleClient(async (url) => {
    const parsed = new URL(url);
    assert.equal(parsed.pathname,"/api/segments");
    assert.equal(parsed.searchParams.get("audio_id"),"13");
    return jsonResponse(200, {items,has_more:false});
  });
  assert.deepEqual((await client.getRecordingSegments(13)).items,items);
  items[1].audio_id=14;
  await assert.rejects(client.getRecordingSegments(13),{code:"recording_mismatch"});
  await assert.rejects(client.getRecordingSegments(-1),{code:"invalid_input"});
});

test("mobile pairing strips only the UI suffix and preserves proxy prefixes", () => {
  const fragment = "#pair=one_time_key_12345678";
  for (const path of ["/mobile/", "/mobile", "/edge/mobile/"]) {
    const base = "https://host.example";
    const url = base + path;
    assert.deepEqual(parsePairingLink(url + fragment), {
      baseUrl: base + (path.startsWith("/edge") ? "/edge" : ""),
      sanitizedUrl: url,
      secret: fragment.slice(6),
    });
  }
  assert.equal(parsePairingLink("https://host.example/mobile-app/" + fragment).baseUrl, "https://host.example/mobile-app");
});

test("LAN HTTP pairing is limited to private IPs and requests remain origin-bound", () => {
  for (const host of ["10.0.0.2", "172.16.0.1", "172.31.255.254", "192.168.7.8", "[fc00::5]", "[fd23::1]"]) {
    const base = "http://" + host + ":8766";
    assert.equal(backendAddressKind(base), "lan-http");
    assert.equal(parsePairingLink(base + "/mobile/#pair=test_secret").baseUrl, base);
    assert.equal(isAllowedTargetOrigin(base, "/api/status"), true);
    assert.equal(isAllowedTargetOrigin(base, "http://10.11.12.13/api/status"), false);
  }
  for (const host of ["example.org", "192.168.1.5.example.org", "10.0.0.1@public.example", "172.15.0.1", "172.32.0.1",
    "169.254.169.254", "[::]", "0.0.0.0", "[2001:db8::8]", "[::ffff:192.168.1.1]", "user@10.0.0.2", "10.1.2.3?foo"]) {
    const base = "http://" + host;
    assert.equal(backendAddressKind(base), null);
    assert.equal(parsePairingLink(base + "/mobile/#pair=test_secret"), null);
    assert.equal(isAllowedTargetOrigin(base, "/api/status"), false);
  }
  assert.equal(backendAddressKind("https://center.example"),"https");
  assert.equal(backendAddressKind("http://127.0.0.2:8766"),"loopback");
});

test("project reporting requires a receipt and only sends public turn fields", async () => {
  const sent = [];
  const client = voiceSampleClient(async (url, init) => {
    assert.equal(new URL(url).pathname, "/api/context/report");
    sent.push(JSON.parse(init.body));
    return jsonResponse(200, sent.length === 1 ? { ok: true } : {
      ok: true, duplicate: true, material_id: "mat:1", source: "agent:B",
    });
  });
  const input = {
    project_id: "Album", session_id: "s", message_id: "m",
    turn: { user: "继续", reply: "核算完成，待核对库存", thinking: "private" },
    analysis: "private",
  };
  await assert.rejects(client.reportProjectTurn({ ...input, project_id: " " }), /Missing project/);
  await assert.rejects(client.reportProjectTurn(input), /Unconfirmed report/);
  assert.equal((await client.reportProjectTurn(input)).material_id, "mat:1");
  assert.deepEqual(sent[0], sent[1]);
  assert.deepEqual(sent[0], {
    project_id: "Album", session_id: "s", message_id: "m",
    turn: { user: "继续", reply: "核算完成，待核对库存" },
  });
});

test("voice playback assembles only contiguous authenticated ranges", async () => {
  const ranges = [];
  const client = voiceSampleClient(async (_, init) => {
    const headers = new Headers(init.headers);
    assert(headers.get("authorization"));
    ranges.push(headers.get("range"));
    const first = ranges.length === 1;
    return new Response(first ? "abc" : "de", {
      status: 206, headers: { "content-range": first ? "bytes 0-2/5" : "bytes 3-4/5" },
    });
  });
  const signal = new AbortController().signal;
  assert.equal(await (await client.recordingBlob(7, signal, 3)).text(), "abcde");
  assert.deepEqual(ranges, ["bytes=0-2", "bytes=3-5"]);
  await assert.rejects(client.recordingBlob(7, signal, 3), { code: "recording_mismatch" });
});

test("voice review sends only the intended final title and scope, ignore never shares", async () => {
  const requests = [];
  const client = voiceSampleClient(async (_, init) => {
    requests.push(JSON.parse(init.body));
    return jsonResponse(200, { ok: true });
  });
  const options = { title: "交接", project_id: "demo", quote: "不共享", audio_id: 7 };
  await client.reviewTodoSuggestion("1", "confirm", options);
  await client.reviewTodoSuggestion("2", "ignore", options);
  await client.reviewTodoSuggestion("3", "confirm");
  assert.deepEqual(requests, [
    { id: "1", action: "confirm", title: "交接", project_id: "demo" },
    { id: "2", action: "ignore" },
    { id: "3", action: "confirm" },
  ]);
});

test("voice review respects device identity, corrected grants and recording times", async () => {
  const { recordingOffset, canPlaySpeech, canCorrectSpeech, isAgentGrant, accessKey } = await import("../src/index.ts");
  const device = { source: "phone", scopes: ["admin", "device:management", "transcript:write"] };
  assert(!isAgentGrant(device));
  assert(isAgentGrant({ scopes: ["admin"], via: "admin-api", client: "desktop-console" }));
  assert(!isAgentGrant({ scopes: ["memory:read"], via: "pair-link:mobile_client" }));
  assert(canPlaySpeech(device.scopes));
  assert(!canPlaySpeech(["transcript:read", "memory:read"]));
  assert(canPlaySpeech(["admin"]));
  assert(canCorrectSpeech(device.scopes));
  assert(canCorrectSpeech(["admin", "transcript:write"]));
  assert.notEqual(accessKey(device), accessKey({ ...device, allowed_sources: [] }));
  assert.equal(accessKey(device), accessKey({ ...device, scopes: [...device.scopes].reverse() }));
  assert.equal(recordingOffset("2026-06-01T08:00:03.500+08:00", "2026-06-01T00:00:00Z"), 3.5);
  assert.equal(recordingOffset("bad", "missing"), null);
});

test("personal voice review sends only the versioned body through the dedicated route", async () => {
  const client = voiceSampleClient(async (url, init) => {
    assert.equal(new URL(url).pathname, "/api/memories/m%3A9/voice-review");
    const headers = new Headers(init.headers);
    assert.equal(headers.get("authorization"), "Bearer tok-sample");
    if (init.method === "GET") return jsonResponse(200, { version: 5, text: "待核对" });
    assert.equal(init.method, "POST");
    assert.equal(headers.get("X-MemoBaton-Admin"), "1");
    assert.deepEqual(JSON.parse(init.body), { version: 5, text: "已核对", reviewed_transcript: true });
    return jsonResponse(409, { code: "conflict" });
  });
  const { version } = await client.getVoiceReview("m:9");
  await assert.rejects(client.reviewVoiceSummary("m:9", {
    version, text: "已核对", reviewed_transcript: true, project_id: "wrong", title: "private",
  }), (e) => e.status === 409);
});

test("review rechecks access after a successful correction", async () => {
  let reads = 0;
  const client = voiceSampleClient(async (_url, init) => {
    if (init.method === "GET") {
      return ++reads === 1
        ? jsonResponse(200, { version: 7, text: "待核对" })
        : jsonResponse(403, { code: "permission_denied" });
    }
    assert.deepEqual(JSON.parse(init.body), { version: 7, text: "取消", reviewed_transcript: true });
    return jsonResponse(200, { ok: true, version: 8 });
  });
  const state = await client.getVoiceReview("m:9");
  assert.deepEqual(state, { version: 7, text: "待核对" });
  await client.reviewVoiceSummary("m:9", { ...state, text: "取消", reviewed_transcript: true });
  await assert.rejects(client.getVoiceReview("m:9"), (e) => e.status === 403);
});

test("audio rejects oversized 200 responses even without Content-Length and cancels streams", async () => {
  for (const known of [false,true]) {
    let cancelled = false;
    const client = voiceSampleClient(async () => new Response(new ReadableStream({
      pull(controller) { controller.enqueue(new Uint8Array(65536)); },
      cancel() { cancelled = true; },
    }), {headers:known?{"content-length":"57600044"}:{}}));
    await assert.rejects(client.recordingWindow(1, new AbortController().signal, 900), { status:413 });
    assert(cancelled);
  }
});

test("session invalidation cancels audio during body delivery", async () => {
  let started;
  const ready = new Promise(resolve=>{started=resolve});
  let cancelled=false;
  const client=voiceSampleClient(async()=>new Response(new ReadableStream({
    pull(){started();},
    cancel(){cancelled=true;},
  }, {highWaterMark:0})));
  const reading=client.recordingWindow(1,new AbortController().signal,10);
  await ready;
  client.invalidateSession();
  await assert.rejects(reading);
  assert(cancelled);
});

test("malformed partial WAV fails closed without a full retry", async () => {
  let requests=0;
  const client=voiceSampleClient(async()=>{
    requests++;
    return new Response(new Uint8Array(4096),{status:206,headers:{"content-range":"bytes 0-4095/57600044"}});
  });
  await assert.rejects(client.recordingWindow(1,new AbortController().signal,10),{code:"recording_mismatch"});
  assert.equal(requests,1);
});

test("pairing uses grant purpose and capture capability, never the client platform", () => {
  const grant = { valid: true, instance_id: "one", purpose: "mobile_client", scopes: ["memory:read"] };
  for (const capture of [true, false]) {
    assert(acceptsClientPairing(grant, capture));
    assert(acceptsClientPairing({ ...grant, scopes: ["admin", "memory:write", "commitments:write", "transcript:write"] }, capture));
    assert(acceptsClientPairing({ ...grant, scopes: ["owner"] }, capture));
    for (const purpose of ["device_record", "desktop_recorder"]) {
      assert.equal(acceptsClientPairing({ ...grant, purpose, scopes: ["transcript:write"] }, capture), capture);
      assert(!acceptsClientPairing({ ...grant, purpose }, capture));
      assert(!acceptsClientPairing({ ...grant, purpose, scopes: ["owner"] }, capture));
    }
    for (const purpose of ["remote_sync", "", "unknown"])
      assert(!acceptsClientPairing({ ...grant, purpose }, capture));
  }
  const result = { ...grant, token: "fake", ok: true };
  assert(matchesPreview(grant, result));
  for (const changed of [{ instance_id: "other" }, { purpose: "device_record" }, { scopes: ["owner"] }, { allowed_sources: ["new"] }])
    assert(!matchesPreview(grant, { ...result, ...changed }));
});
test("403 rechecks live access, keeps unrelated denials and retires late data after source or scope changes", async () => {
  const original = { source: "phone", scopes: ["device:management", "transcript:write"] };
  for (const changed of [{...original, scopes:["memory:read","transcript:write"]}, {...original,source:"other"}, {...original,allowed_sources:["one"]}, null]) {
    let checks=0, expired=0, status=409, release;
    const pending = new Promise(resolve=>{release=resolve});
    const client=voiceSampleClient(async url=>{
      if (url.endsWith("/get_my_permissions")) {
        checks++;
        if (checks === 1) return Response.json(original);
        return changed ? Response.json(changed) : Response.json({}, {status:403});
      }
      if (url.includes("projects")) return pending;
      return Response.json({}, {status});
    },{onUnauthorized:()=>expired++});
    client.bindAccess(original);
    const session=client.sessionSignal;
    await assert.rejects(client.listTodos(), {status:409});
    assert.equal(checks,0);
    status=403;
    await assert.rejects(client.listTodos(), {status:403});
    assert.equal(session.aborted,false);
    const late = client.listProjects();
    await assert.rejects(client.listTodos());
    release(Response.json({items:[{title:"sensitive"}]}));
    await assert.rejects(late, {name:"StaleTargetResponseError"});
    assert.equal(session.aborted,true);
    assert.equal(expired,1);
    assert.equal(checks,2);
  }
});

test("sensitive denial blocks old and new reads immediately, only the new permissions check can resume", async () => {
  const identity = { source: "phone", scopes: ["device:management"] };
  const probes = [], held = [];
  let release;
  const late = new Promise(resolve => { release = resolve; });
  const client = voiceSampleClient(async url => {
    if (url.endsWith("/get_my_permissions")) return new Promise(resolve => probes.push(resolve));
    if (url.includes("projects")) return late;
    return Response.json({}, { status: 403 });
  });
  client.bindAccess(identity);
  client.onAccessHold(value => held.push(value));
  const cache = client.getCache();
  const keys = [client.getTarget().id, client.getCurrentPrincipalKey(), "evidence"];
  cache.set(...keys, "private");
  const old = client.listProjects();
  const unrelated = assert.rejects(client.listTokens());
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(held, []);
  const denied = assert.rejects(client.listTodos(), { status: 403 });
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(probes.length, 2);
  assert.deepEqual(held, [true]);
  assert.equal(cache.get(...keys), undefined);
  await assert.rejects(client.listProjects(), { name: "StaleTargetResponseError" });
  probes[0](Response.json(identity));
  await unrelated;
  assert.deepEqual(held, [true]);
  probes[1](Response.json(identity));
  await denied;
  assert.deepEqual(held, [true, false]);
  release(Response.json({ items: ["late"] }));
  await assert.rejects(old, { name: "StaleTargetResponseError" });
});

test("scene sharing pins the grant and hub, strips extra fields and never replays under a refreshed token", async () => {
  let calls = 0;
  const payload = {
    project_id: "Alpha", project_name: "A", expected_summary: "private public", text: "Updated public copy!", confirmed: true,
  };
  const credentials = new MemoryCredentialStore({ center: "owner" });
  const client = voiceSampleClient(async (url, init) => {
    calls++;
    assert.equal(new URL(url).pathname, "/api/memories/m%3A1/share");
    assert.equal(new Headers(init.headers).get("X-MemoBaton-Instance-Id"), "inst-1");
    assert.equal(new Headers(init.headers).get("X-MemoBaton-Admin"), "1");
    assert.deepEqual(JSON.parse(init.body), payload);
    return Response.json({ code: "token_required" }, { status: 401 });
  }, { credentialStore: credentials, refreshToken: () => assert.fail("unexpected retry") });
  const bound = { instance: "inst-1", principal: client.getCurrentPrincipalKey() };
  const send = () => client.shareScene("m:1", { ...payload, audio_id: 3, transcript: "secret", segment_id: 5 }, bound);
  await assert.rejects(send, ApiError);
  credentials.set("center", "other");
  await assert.rejects(send, StaleTargetResponseError);
  credentials.set("center", "owner");
  client.switchTarget({ ...client.getTarget(), instanceId: "inst-2" });
  await assert.rejects(send, StaleTargetResponseError);
  assert.equal(calls, 1);
});

test("cloud speech pins owner requests to the hub and drops late results on switch", async () => {
  const target = {
    id: "hub-a", mode: "remote", runtime: "rust", baseUrl: "http://127.0.0.1:18781",
    label: "A", credentialRef: "hub-a", instanceId: "inst-a", status: "online",
  };
  for (const method of ["listCloudSpeechModels", "testCloudSpeech"]) {
    let finish;
    let sent;
    const client = new MemoBatonClient({
      target,
      credentialStore: new MemoryCredentialStore({ "hub-a": "owner" }),
      requestAdapter: new FetchRequestAdapter({
        fetchImpl: (url, init) => {
          sent = { url, ...init };
          return new Promise(resolve => { finish = resolve; });
        },
      }),
    });
    const draft = { base_url: "http://127.0.0.1:12345/v1", api_key: "fake-key", cloud_consent: true };
    if (method === "testCloudSpeech") draft.model = "m42";
    const pending = client[method](draft);
    assert.equal(sent.method, "POST");
    assert.equal(sent.redirect, "error");
    const headers = new Headers(sent.headers);
    assert.equal(headers.get("X-MemoBaton-Instance-Id"), "inst-a");
    assert.equal(headers.get("X-MemoBaton-Admin"), "1");
    assert.equal(headers.get("Authorization"), "Bearer owner");
    assert.equal(sent.url, target.baseUrl + "/api/admin/cloud-speech/" + (draft.model ? "test" : "models"));
    assert.deepEqual(JSON.parse(sent.body), draft);
    client.switchTarget({ ...target, id: "hub-b", instanceId: "inst-b" });
    assert(sent.signal.aborted);
    finish(jsonResponse(200, { text: "late", models: ["late"] }));
    await assert.rejects(pending, StaleTargetResponseError);
  }
});

test("voice samples stay inside the selected segment and never reuse a wider window", async () => {
  const wav = Buffer.alloc(44 + 32000 * 10);
  wav.write("RIFF"); wav.writeUInt32LE(wav.length - 8, 4);
  wav.write("WAVEfmt ", 8); wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(16000, 24); wav.writeUInt32LE(32000, 28);
  wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34);
  wav.write("data",36); wav.writeUInt32LE(wav.length - 44, 40);
  wav.fill(7, 44 + 32000, 44 + 64000);
  const client = voiceSampleClient(async (_, init) => {
    const [start, end] = new Headers(init.headers).get("range").match(/\d+/g).map(Number);
    return new Response(wav.subarray(start, end+1), {
      status:206, headers:{"Content-Range":"bytes "+start+"-"+end+"/"+wav.length},
    });
  });
  const signal = new AbortController().signal;
  const wide = await client.recordingWindow(1,signal,0);
  const cut = await client.recordingWindow(1,signal,1,wide,2);
  const bytes = Buffer.from(await cut.blob.arrayBuffer());
  assert.equal(bytes.length, 32044);
  assert.equal(bytes.readUInt32LE(40), 32000);
  assert(bytes.subarray(44).every(x => x === 7));
  await assert.rejects(client.recordingWindow(1,signal,1,wide,1), {code:"recording_mismatch"});
});

test("task source writes pin the instance and only send one changed switch", async () => {
  const client = voiceSampleClient(async (url, init) => {
    assert.match(String(url), /\/api\/admin\/todo-sources$/);
    const headers = new Headers(init.headers);
    assert.equal(headers.get("X-MemoBaton-Instance-Id"), "inst-1");
    if (init.method === "PUT") {
      assert.equal(headers.get("X-MemoBaton-Admin"), "1");
      assert.deepEqual(JSON.parse(init.body), {source:"agent",enabled:false});
    }
    return Response.json({agent:init.method === "GET", voice:true});
  });
  assert.deepEqual(await client.getTodoSources(), {agent:true,voice:true});
  assert.deepEqual(await client.updateTodoSource("agent",false), {agent:false,voice:true});
});

test("history confirmation never follows a center change", async () => {
  let calls = 0;
  const client = voiceSampleClient(async (url, options) => {
    calls++;
    assert.equal(new Headers(options.headers).get("X-MemoBaton-Instance-Id"),"inst-1");
    assert.deepEqual(JSON.parse(options.body),{confirm:true,cursor:null});
    client.switchTarget({...client.getTarget(), id:"other", instanceId:"inst-2"});
    return jsonResponse(200,{matched:1,next:{revision:1,until:9}});
  });
  await assert.rejects(client.matchVoiceHistory(null,new AbortController().signal),StaleTargetResponseError);
  assert.equal(calls,1);
});
