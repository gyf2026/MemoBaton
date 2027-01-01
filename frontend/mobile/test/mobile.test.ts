import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  AndroidWebViewBridge,
  BrowserMockBridge,
  NativeProxyRequestAdapter,
} from "../src/bridge/nativeBridge.ts";
import {
  describeMicPermissionBanner,
  formatMemoryKindLabel,
  isSegmentItem,
  pairingSuffix,
  pluginInstallStateLabel,
} from "../src/components/statusHelpers.ts";
import {
  MemophinClient,
  MemoryCredentialStore,
  StaleTargetResponseError,
  TargetScopedCache,
  getPluginVisualState,
  type BackendTarget,
  type RequestAdapter,
  type RequestAdapterInput,
  type RequestAdapterResponse,
} from "../src/sdk/index.ts";
import { DEFAULT_TARGETS, MobileAppController } from "../src/state/appController.ts";

function jsonResponse(status: number, body: unknown): RequestAdapterResponse {
  const text = status === 204 ? "" : JSON.stringify(body);
  return {
    ok: status >= 200 && status < 300,
    status,
    headers: new Headers({ "Content-Type": "application/json" }),
    async json() {
      return text ? JSON.parse(text) : null;
    },
    async text() {
      return text;
    },
    async blob() {
      return new Blob([text], { type: "application/json" });
    },
    body: null,
  };
}

function createFakeAdapter(
  handler: (req: RequestAdapterInput) => Promise<RequestAdapterResponse>,
): RequestAdapter {
  return {
    request(req) {
      return handler(req);
    },
  };
}

const TARGET_A: BackendTarget = {
  id: "local",
  mode: "local",
  baseUrl: "http://127.0.0.1:18801",
  label: "目标 A",
  credentialRef: "local",
  status: "idle",
};

const TARGET_B: BackendTarget = {
  id: "remote",
  mode: "remote",
  baseUrl: "http://127.0.0.1:18802",
  label: "目标 B",
  credentialRef: "remote",
  status: "idle",
};

describe("offline-first boot", () => {
  it("boots cleanly with zero configured backend and preserves queued clips count", async () => {
    const bridge = new BrowserMockBridge({
      initialPermission: "prompt",
      initialQueuedClips: 3,
      initialLocalHostRunning: false,
    });
    const controller = new MobileAppController({
      bridge,
      targets: [
        {
          id: "local",
          mode: "local",
          baseUrl: "",
          label: "未配置本地",
          credentialRef: "local",
          status: "idle",
        },
      ],
    });

    await controller.boot();
    const snap = controller.getSnapshot();
    assert.equal(snap.activeTarget.status, "offline");
    assert.equal(snap.recorder.queuedClips, 3);
    assert.equal(snap.localHost.running, false);
    assert.ok(snap.connectionError);
  });
});

describe("target switch isolation and delayed response dropping", () => {
  it("drops delayed response from A after switching to B and isolates cache", async () => {
    let resolveDelayedA!: (res: RequestAdapterResponse) => void;
    const delayedAPromise = new Promise<RequestAdapterResponse>((resolve) => {
      resolveDelayedA = resolve;
    });

    const adapter = createFakeAdapter(async (req) => {
      if (req.baseUrl === TARGET_A.baseUrl && req.path.startsWith("/api/memories")) {
        return delayedAPromise;
      }
      if (req.baseUrl === TARGET_B.baseUrl && req.path.startsWith("/api/memories")) {
        return jsonResponse(200, {
          items: [{ id: "b-1", kind: "summary", text: "来自 B 的记忆", source: "b", source_kind: "device", time: "2026-12-24T10:00:00Z" }],
          has_more: false,
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { serve: { running: true, version: "1.7.64" } });
    });

    const cache = new TargetScopedCache<string, unknown>();
    const client = new MemophinClient({
      target: TARGET_A,
      requestAdapter: adapter,
      credentialStore: new MemoryCredentialStore(),
      cache,
    });

    const inFlightA = client.getMemories({ limit: 30 });
    client.switchTarget(TARGET_B);
    const resB = await client.getMemories({ limit: 30 });
    assert.equal(resB.items?.[0]?.id, "b-1");

    resolveDelayedA(
      jsonResponse(200, {
        items: [{ id: "a-1", kind: "summary", text: "来自 A 的延迟记忆", source: "a", source_kind: "device", time: "2026-12-24T09:00:00Z" }],
        has_more: false,
      }),
    );

    await assert.rejects(inFlightA, (err) => err instanceof StaleTargetResponseError);

    const principal = client.getCurrentPrincipalKey();
    const cachedB = cache.get(TARGET_B.id, principal, "memories:?limit=30") as { items?: Array<{ id: string }> } | undefined;
    assert.equal(cachedB?.items?.[0]?.id, "b-1");
    assert.equal(cache.get(TARGET_A.id, principal, "memories:?limit=30"), undefined);
  });

  it("keeps current target selected when target B returns 401", async () => {
    const bridge = new BrowserMockBridge({ initialPermission: "granted" });
    const adapter = createFakeAdapter(async (req) => {
      if (req.baseUrl === TARGET_B.baseUrl) {
        return jsonResponse(401, { code: "token_required", error: "需要有效令牌" });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { serve: { running: true } });
    });

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_A, TARGET_B],
      initialTargetId: TARGET_A.id,
      requestAdapter: adapter,
    });

    await controller.boot();
    const res = await controller.switchTarget(TARGET_B.id);
    assert.equal(res.switched, false);
    assert.equal(controller.getSnapshot().activeTargetId, TARGET_A.id);
    assert.equal(controller.getSnapshot().switchError?.status, 401);
    assert.equal(
      controller.getSnapshot().targets.find((t) => t.id === TARGET_B.id)?.status,
      "unauthorized",
    );
  });
});

describe("plugin toggle isolation, preview safety, and visual state", () => {
  it("toggles plugin strictly against the currently selected backend target", async () => {
    const calls: Array<{ baseUrl: string; path: string; admin: string | undefined }> = [];
    const bridge = new BrowserMockBridge({ initialPermission: "granted" });
    const adapter = createFakeAdapter(async (req) => {
      if (req.method === "POST" && req.path !== "/api/context/list_todos") {
        calls.push({ baseUrl: req.baseUrl ?? "", path: req.path, admin: req.headers?.["X-MemoBaton-Admin"] });
        return jsonResponse(200, {
          ok: true,
          plugin_id: "insights",
          action: "disable",
          plugin: { selected: false, enabled: false, installed: true, state: "off" },
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, {
          components: {
            insights: { selected: true, enabled: true, installed: true, state: "running" },
          },
          selected: ["insights"],
          enabled: ["insights"],
          disabled: [],
        });
      }
      return jsonResponse(200, { serve: { running: true } });
    });

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_A, TARGET_B],
      initialTargetId: TARGET_A.id,
      requestAdapter: adapter,
    });
    await controller.boot();
    await controller.switchTarget(TARGET_B.id);
    const ok = await controller.togglePlugin("insights", false);

    assert.equal(ok, true);
    assert.equal(calls.length, 1);
    assert.equal(calls[0]?.baseUrl, TARGET_B.baseUrl);
    assert.equal(calls[0]?.path, "/api/admin/plugins/insights/disable");
    assert.equal(calls[0]?.admin, "1");
    assert.equal(controller.getSnapshot().lastMutatedTargetId, TARGET_B.id);
  });

  it("sends uninstall dry_run and update check_only in JSON body without query params", async () => {
    const recorded: Array<{ path: string; body: string }> = [];
    const adapter = createFakeAdapter(async (req) => {
      recorded.push({ path: req.path, body: typeof req.body === "string" ? req.body : "" });
      return jsonResponse(200, { ok: true, dry_run: true, check_only: true });
    });
    const client = new MemophinClient({
      target: TARGET_A,
      requestAdapter: adapter,
      credentialStore: new MemoryCredentialStore(),
    });
    await client.uninstallPlugin("insights");
    await client.updatePlugin("insights", { checkOnly: true });

    assert.equal(recorded[0]?.path, "/api/admin/plugins/insights/uninstall");
    assert.equal(recorded[0]?.path.includes("?"), false);
    assert.equal(recorded[0]?.body, '{"dry_run":true}');
    assert.equal(recorded[1]?.path, "/api/admin/plugins/insights/update");
    assert.equal(recorded[1]?.path.includes("?"), false);
    assert.equal(recorded[1]?.body, '{"check_only":true}');
  });

  it("distinguishes running, low_power_paused, disabled, and error plugin states", () => {
    assert.equal(
      getPluginVisualState({ selected: true, enabled: true, installed: true, state: "running" }),
      "running",
    );
    assert.equal(
      getPluginVisualState({
        selected: true,
        enabled: true,
        installed: true,
        low_power_paused: true,
        state: "standby",
      }),
      "low_power_paused",
    );
    assert.equal(
      getPluginVisualState({ selected: false, enabled: false, installed: true, state: "off" }),
      "disabled",
    );
    assert.equal(
      getPluginVisualState({
        selected: true,
        enabled: true,
        installed: true,
        last_error: "model missing",
      }),
      "error",
    );
  });
});

describe("native bridge boundary", () => {
  it("blocks cross-origin requests inside AndroidWebViewBridge.device.request", async () => {
    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({ mode: "local", recording_state: "recording", recording_queued: 2 }),
      getLocalConsoleToken: () => "tok-local",
    });
    const rec = await bridge.device.recorder.getState();
    assert.equal(rec.status, "recording");
    assert.equal(rec.queuedClips, 2);
    assert.equal(await bridge.device.credentials.get("local"), "tok-local");

    await assert.rejects(
      bridge.device.request!({
        boundBaseUrl: "http://127.0.0.1:8766",
        path: "http://evil.example.com/api/admin/plugins",
      }),
      /不一致|cross_origin/,
    );
  });
});

describe("Rust backend switching, native proxy adapter, and segment rendering", () => {
  it("keeps the local center during failed, mismatched and cancelled remote checks", async () => {
    let status = 503;
    const controller = new MobileAppController({
      bridge: new BrowserMockBridge(),
      loadPageData: false,
      requestAdapter: createFakeAdapter(async (req) => {
        assert.equal(req.path, "/api/instance");
        assert.equal(new Headers(req.headers).has("Authorization"), false);
        return jsonResponse(status, { instance_id: "observed" });
      }),
    });
    const remote = { ...DEFAULT_TARGETS[1], baseUrl: "http://192.168.1.2:8766", instanceId: "saved" };
    await assert.rejects(controller.checkRemoteCenter(remote));
    status = 200;
    await assert.rejects(controller.checkRemoteCenter(remote), /实例已变化/);
    await controller.checkRemoteCenter({ ...remote, instanceId: "observed" });
    assert.equal(controller.getSnapshot().activeTargetId, "local-rust");
    controller.dispose();
  });

  it("exposes local-rust and remote-rust default targets and syncs native active target on switch", async () => {
    const nativeCalls: Array<{ op: string; args: unknown[] }> = [];
    const bridge = new AndroidWebViewBridge({
      getState: () =>
        JSON.stringify({
          mode: "local",
          local_runtime: "rust",
          rust_server_available: false,
          local_host_running: false,
          local_host_error: "未打包 libmemophin_rust_server.so",
          recording_state: "idle",
        }),
      setActiveTarget: (mode, baseUrl, token) => {
        nativeCalls.push({ op: "setActiveTarget", args: [mode, baseUrl, token] });
        return "{}";
      },
      setLocalRuntime: (runtime) => {
        nativeCalls.push({ op: "setLocalRuntime", args: [runtime] });
        return JSON.stringify({
          mode: "local",
          local_runtime: runtime,
          rust_server_available: false,
          local_host_running: false,
        });
      },
    });

    const adapter = createFakeAdapter(async (req) => {
      if (req.baseUrl === "http://127.0.0.1:19002") {
        return jsonResponse(401, { code: "token_required", error: "unauthorized" });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { runtime: "rust" });
    });

    assert.deepEqual(
      DEFAULT_TARGETS.map((t) => t.id),
      ["local-rust", "remote-rust"],
    );

    const controller = new MobileAppController({
      bridge,
      requestAdapter: adapter,
    });
    await controller.boot();
    assert.equal(controller.getSnapshot().localHost.preferredRuntime, "rust");
    assert.equal(controller.getSnapshot().localHost.rustBinaryAvailable, false);
    assert.equal(controller.getSnapshot().localHost.lastError, "未打包 libmemophin_rust_server.so");

    controller.updateTargetUrl("remote-rust", "http://127.0.0.1:19002");

    // Failed probe to remote-rust must NOT switch native target away from local-rust
    const nativeCallsBeforeFail = nativeCalls.length;
    const failSwitch = await controller.switchTarget("remote-rust");
    assert.equal(failSwitch.switched, false);
    assert.equal(controller.getSnapshot().activeTargetId, "local-rust");
    assert.equal(nativeCalls.length, nativeCallsBeforeFail);

    controller.updateTargetUrl("remote-rust", "http://127.0.0.1:19001");
    const okSwitch = await controller.switchTarget("remote-rust");
    assert.equal(okSwitch.switched, true);
    assert.equal(controller.getSnapshot().activeTargetId, "remote-rust");
    assert.deepEqual(nativeCalls[nativeCalls.length - 1], {
      op: "setActiveTarget",
      args: ["remote", "http://127.0.0.1:19001", ""],
    });

    await controller.setLocalRuntime("rust");
    assert.equal(controller.getSnapshot().localHost.preferredRuntime, "rust");
    assert.equal(controller.getSnapshot().localHost.available, false);
  });

  it("ignores obsolete runtime preferences when the Rust binary is missing", async () => {
    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({
        local_runtime: "python",
        python_runtime_compiled: true,
        local_host_running: false,
        rust_server_available: false,
      }),
    });
    const host = await bridge.device.backend.getLocalHostStatus();
    assert.equal(host.preferredRuntime, "rust");
    assert.equal(host.available, false);
    assert.equal(host.runtime, "none");
  });

  it("routes MemophinClient requests through NativeProxyRequestAdapter, encodes binary PCM, and blocks cross-origin", async () => {
    const captured: Array<Record<string, unknown>> = [];
    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({ mode: "local", loopback_url: "http://127.0.0.1:8766" }),
      proxyRequest: (requestJson) => {
        const parsed = JSON.parse(requestJson) as Record<string, unknown>;
        captured.push(parsed);
        if (parsed.method === "POST" && parsed.path === "/api/recordings") {
          return JSON.stringify({ status: 204, headers: {}, body: "" });
        }
        return JSON.stringify({
          status: 200,
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ items: [] }),
        });
      },
    });

    const proxyAdapter = new NativeProxyRequestAdapter(bridge);
    const creds = new MemoryCredentialStore({ "local-rust": "tok-123" });
    const client = new MemophinClient({
      target: {
        id: "local-rust",
        mode: "local",
        baseUrl: "http://127.0.0.1:8766",
        label: "本地 Memo",
        credentialRef: "local-rust",
        status: "online",
      },
      requestAdapter: proxyAdapter,
      credentialStore: creds,
    });

    await client.getMemories({ limit: 10 });
    assert.equal(captured.length, 1);
    assert.equal(captured[0]?.url, "http://127.0.0.1:8766/api/memories?limit=10");
    assert.equal(
      (captured[0]?.headers as Record<string, string>)?.Authorization,
      "Bearer tok-123",
    );

    const pcm = new Uint8Array([0x01, 0x02, 0x03, 0x04]);
    const uploadRes = await client.uploadRecording(pcm, {
      recordingId: "0123456789abcdef01234567",
      recordedAtMs: 1700000000000,
    });
    assert.equal(uploadRes.ok, true);
    assert.equal(uploadRes.status, 204);
    assert.equal(captured[1]?.bodyBase64, Buffer.from(pcm).toString("base64"));
    assert.equal(
      (captured[1]?.headers as Record<string, string>)?.["recording-id"],
      "0123456789abcdef01234567",
    );

    await assert.rejects(
      proxyAdapter.request({
        method: "GET",
        baseUrl: "http://127.0.0.1:8766",
        path: "https://evil.example.com/steal",
      }),
      /cross_origin|不一致/,
    );
  });

  it("handles both memories and transcribed segments with audio badges in search results", async () => {
    const bridge = new BrowserMockBridge({ initialPermission: "granted" });
    const adapter = createFakeAdapter(async (req) => {
      if (req.path.startsWith("/api/memories/search")) {
        return jsonResponse(200, {
          query: "会议",
          items: [
            {
              id: "seg-1",
              kind: "segment",
              text: "下午三点讨论 Rust ASR 集成进度",
              source: "phone-mic",
              source_kind: "mic",
              time: "2026-12-24T15:00:00Z",
              has_audio: true,
            },
            {
              id: "mem-1",
              kind: "summary",
              display_title: "项目同步",
              text: "总结了本周里程碑",
              source: "local-rust",
              source_kind: "device",
              time: "2026-12-24T16:00:00Z",
              has_audio: false,
            },
          ],
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { serve: { running: true } });
    });

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_A],
      requestAdapter: adapter,
    });
    await controller.boot();
    await controller.loadMemories("会议");

    const items = controller.getSnapshot().memories;
    assert.equal(items.length, 2);
    assert.equal(isSegmentItem(items[0]!), true);
    assert.equal(items[0]?.has_audio, true);
    assert.equal(formatMemoryKindLabel(items[0]?.kind), "转写片段");
    assert.equal(isSegmentItem(items[1]!), false);
    assert.equal(formatMemoryKindLabel(items[1]?.kind), "总结");
  });
});

function createMapStorage() {
  const map = new Map<string, string>();
  return {
    getItem(key: string) {
      return map.has(key) ? (map.get(key) ?? null) : null;
    },
    setItem(key: string, value: string) {
      map.set(key, String(value));
    },
    removeItem(key: string) {
      map.delete(key);
    },
    dump() {
      return Object.fromEntries(map.entries());
    },
  };
}

describe("Round 3 persistence, origin/instance invalidation, bridge V2, and real ask", () => {
  it("restores persisted remote target & token on restart without starting local Core", async () => {
    const sharedStorage = createMapStorage();
    let localHostStartCalls = 0;

    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        assert.equal(req.baseUrl, "http://10.0.0.5:8766");
        assert.equal(req.headers?.Authorization, "Bearer lk_remote_secret");
        return jsonResponse(200, {
          instance_id: "inst-remote-1",
          model_configured: { ask: true, organize: true, summary: false },
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { items: [] });
    });

    // Session 1: configure remote-rust target, save token, switch to it
    const bridge1 = new BrowserMockBridge({ storage: sharedStorage, initialLocalHostRunning: false });
    const origStart1 = bridge1.device.backend.startLocalHost;
    bridge1.device.backend.startLocalHost = async () => {
      localHostStartCalls += 1;
      return origStart1();
    };
    const ctrl1 = new MobileAppController({ bridge: bridge1, requestAdapter: adapter });
    await ctrl1.boot();
    ctrl1.updateTargetUrl("remote-rust", "http://10.0.0.5:8766");
    await ctrl1.setTargetToken("remote-rust", "lk_remote_secret");
    const switched = await ctrl1.switchTarget("remote-rust");
    assert.equal(switched.switched, true);
    assert.equal(ctrl1.getSnapshot().activeTargetId, "remote-rust");

    // Persisted targets JSON must NEVER contain raw tokens
    const rawTargetsJson = sharedStorage.getItem("memobaton_targets_v1") ?? "";
    assert.ok(rawTargetsJson.includes("remote-rust"));
    assert.equal(rawTargetsJson.includes("lk_remote_secret"), false);

    // Session 2: simulated app restart with fresh bridge/controller sharing storage
    const bridge2 = new BrowserMockBridge({ storage: sharedStorage, initialLocalHostRunning: false });
    bridge2.device.backend.startLocalHost = async () => {
      localHostStartCalls += 1;
      throw new Error("should not auto-start local core for remote target");
    };
    const ctrl2 = new MobileAppController({ bridge: bridge2, requestAdapter: adapter });
    await ctrl2.boot();

    const snap2 = ctrl2.getSnapshot();
    assert.equal(snap2.activeTargetId, "remote-rust");
    assert.equal(snap2.activeTarget.baseUrl, "http://10.0.0.5:8766");
    assert.equal(snap2.activeTarget.instanceId, "inst-remote-1");
    assert.equal(snap2.activeTarget.status, "online");
    assert.equal(snap2.llmConfigured?.ask, true);
    assert.equal(bridge2.device.credentials.get("remote-rust"), "lk_remote_secret");
    assert.equal(localHostStartCalls, 0);
  });

  it("clears token, instanceId, cache, and ask history when target URL origin changes", async () => {
    const syncCalls: Array<{ mode: string; url: string; token: string; targetId?: string }> = [];
    const tokens = new Map<string, string>([["remote-rust", "lk_old_origin"]]);
    let savedConfig = JSON.stringify({
      activeTargetId: "remote-rust",
      targets: [
        {
          id: "remote-rust",
          mode: "remote",
          runtime: "remote",
          baseUrl: "http://10.0.0.10:8766",
          label: "远程 Memo",
          credentialRef: "remote-rust",
          instanceId: "inst-old",
          status: "online",
        },
      ],
    });

    const bridge = new AndroidWebViewBridge({
      getState: () =>
        JSON.stringify({
          mode: "remote",
          active_target_id: "remote-rust",
          instance_id: "inst-local",
          local_auth_ready: true,
          rust_server_available: true,
        }),
      loadTargetsConfig: () => savedConfig,
      saveTargetsConfig: (json) => {
        savedConfig = json;
        return "ok";
      },
      getTargetToken: (id) => tokens.get(id) ?? "",
      setTargetToken: (id, tok) => {
        tokens.set(id, tok);
        return "ok";
      },
      clearTargetToken: (id) => {
        tokens.delete(id);
        return "ok";
      },
      setActiveTargetV2: (targetId, mode, _runtime, baseUrl, _instanceId, token) => {
        syncCalls.push({ mode, url: baseUrl, token, targetId });
        return "{}";
      },
    });

    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        return jsonResponse(200, { instance_id: "inst-old" });
      }
      if (req.path === "/api/memories?limit=20&offset=0") {
        return jsonResponse(200, {
          items: [{ id: "m-old", kind: "summary", text: "old origin memory", source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
        });
      }
      if (req.path === "/api/admin/ask") {
        return jsonResponse(200, {
          answer: "old origin answer",
          sources: [],
          model: "mock",
          used_llm: true,
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { ok: true });
    });

    const ctrl = new MobileAppController({ bridge, requestAdapter: adapter });
    await ctrl.boot();

    assert.equal(ctrl.getSnapshot().localHost.available, true);
    assert.equal(ctrl.getSnapshot().localHost.localAuthReady, true);
    assert.equal(ctrl.getSnapshot().memories.length, 1);
    await ctrl.askQuestion("hello?");
    assert.equal(ctrl.getSnapshot().askEntries.length, 1);

    // Same origin (trailing slash only) preserves token and instanceId
    ctrl.updateTargetUrl("remote-rust", "http://10.0.0.10:8766/");
    assert.equal(tokens.get("remote-rust"), "lk_old_origin");
    assert.equal(ctrl.getSnapshot().activeTarget.instanceId, "inst-old");

    // Different origin MUST wipe token, instanceId, cache, askEntries, and sync empty token to native
    ctrl.updateTargetUrl("remote-rust", "https://10.0.0.20:8766");
    assert.equal(tokens.has("remote-rust"), false);
    assert.equal(ctrl.getSnapshot().activeTarget.instanceId, null);
    assert.equal(ctrl.getSnapshot().activeTarget.status, "idle");
    assert.equal(ctrl.getSnapshot().memories.length, 0);
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);
    const principal = ctrl.getClient().getCurrentPrincipalKey();
    assert.equal(ctrl.getClient().getCache().get("remote-rust", principal, "memories:?limit=20&offset=0"), undefined);
    const lastSync = syncCalls[syncCalls.length - 1];
    assert.equal(lastSync?.url, "https://10.0.0.20:8766");
    assert.equal(lastSync?.token, "");
    assert.equal(lastSync?.targetId, "remote-rust");
  });

  it("invalidates target cache and ask history when status.instance_id changes", async () => {
    let serverInstance = "inst-A";
    const bridge = new BrowserMockBridge({ storage: createMapStorage() });
    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        return jsonResponse(200, { instance_id: serverInstance });
      }
      if (req.path === "/api/memories?limit=20&offset=0") {
        return jsonResponse(200, {
          items: [{ id: `mem-${serverInstance}`, kind: "summary", text: serverInstance, source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
        });
      }
      if (req.path === "/api/admin/ask") {
        return jsonResponse(200, { answer: `ans-${serverInstance}`, sources: [], model: "m", used_llm: true });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { ok: true });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A], requestAdapter: adapter });
    await ctrl.boot();
    assert.equal(ctrl.getSnapshot().activeTarget.instanceId, "inst-A");
    await ctrl.askQuestion("first?");
    assert.equal(ctrl.getSnapshot().askEntries.length, 1);

    // Server replaced/re-initialized with a new instance_id at the same URL
    serverInstance = "inst-B";
    await ctrl.refreshBackendData();

    assert.equal(ctrl.getSnapshot().activeTarget.instanceId, "inst-B");
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);
    assert.equal(ctrl.getSnapshot().memories[0]?.id, "mem-inst-B");
  });

  it("calls /api/admin/ask, isolates history across targets, and handles llm_not_configured honestly", async () => {
    const bridge = new BrowserMockBridge();
    let askMode: "ok" | "not_configured" = "ok";
    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        return jsonResponse(200, { instance_id: req.baseUrl === TARGET_A.baseUrl ? "ia" : "ib" });
      }
      if (req.path === "/api/admin/ask") {
        assert.equal(req.headers?.["X-MemoBaton-Admin"], "1");
        if (askMode === "not_configured") {
          return jsonResponse(400, { code: "llm_not_configured", error: "未配置语言模型" });
        }
        return jsonResponse(200, {
          answer: `来自 ${req.baseUrl} 的真实回答`,
          sources: [{ id: "src-1", kind: "segment", title: "站会", text: "今天完成联调", source: "mic", time: "2026-12-24T09:00:00Z" }],
          model: "gpt-4o-mini",
          used_llm: true,
        });
      }
      if (req.path === "/api/admin/llm") {
        const body = JSON.parse(String(req.body ?? "{}")) as { base_url?: string; consent?: boolean };
        if (body.base_url?.startsWith("https://") && !body.consent) {
          return jsonResponse(400, { code: "consent_required", error: "需要同意" });
        }
        return jsonResponse(200, { ok: true, configured: true, provider: "openai", model: "gpt-4o-mini", base_url: body.base_url ?? "", has_api_key: true });
      }
      if (req.path === "/api/recordings/status") {
        return jsonResponse(401, { code: "token_required", error: "需要令牌" });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      return jsonResponse(200, { items: [] });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A, TARGET_B], requestAdapter: adapter });
    await ctrl.boot();

    const entryA = await ctrl.askQuestion("会议说了什么？");
    assert.equal(entryA?.usedLlm, true);
    assert.equal(entryA?.sources.length, 1);
    assert.match(entryA?.answer ?? "", /18801/);

    // Switching to target B must NOT leak target A's ask history
    await ctrl.switchTarget(TARGET_B.id);
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);

    // llm_not_configured returns honest error entry without fabricated answer
    askMode = "not_configured";
    const errEntry = await ctrl.askQuestion("再问一次");
    assert.equal(errEntry?.usedLlm, false);
    assert.equal(errEntry?.errorCode, "llm_not_configured");
    assert.equal(ctrl.getSnapshot().askErrorCode, "llm_not_configured");
    assert.match(errEntry?.answer ?? "", /未配置语言模型/);

    // Non-loopback LLM without consent fails with consent_required
    const badLlm = await ctrl.configureLlm({
      provider: "openai",
      base_url: "https://api.openai.com/v1",
      consent: false,
    });
    assert.equal(badLlm.ok, false);
    assert.equal(badLlm.code, "consent_required");

    // Recording auth check reports 401 honestly
    const recAuth = await ctrl.verifyRecordingAuth();
    assert.equal(recAuth.ok, false);
    assert.equal(ctrl.getSnapshot().recordingAuthState, "unauthorized");
  });
});

describe("Round 4 memory pagination and plugin install_state", () => {
  it("loads >100 memories across multiple pages, deduplicates overlapping IDs, and stops when has_more is false", async () => {
    const total = 125;
    const allItems = Array.from({ length: total }, (_, idx) => ({
      id: `m:${idx + 1}`,
      kind: "summary",
      text: `memory item ${idx + 1}`,
      source: "phone-mic",
      source_kind: "device",
      time: `2026-12-24T10:${String(Math.floor(idx / 60)).padStart(2, "0")}:${String(idx % 60).padStart(2, "0")}Z`,
    }));

    const requestedOffsets: number[] = [];
    const bridge = new BrowserMockBridge();
    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        return jsonResponse(200, { instance_id: "inst-pag" });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      if (req.path.startsWith("/api/memories?")) {
        const qs = new URLSearchParams(req.path.split("?")[1] ?? "");
        const limit = Number(qs.get("limit") ?? 20);
        const offset = Number(qs.get("offset") ?? 0);
        requestedOffsets.push(offset);
        const slice = allItems.slice(offset, offset + limit);
        // Inject an overlapping ID from the previous page on page 2 (offset=20)
        const items =
          offset === 20 && allItems[19]
            ? [allItems[19], ...slice]
            : slice;
        const hasMore = offset + limit < total;
        return jsonResponse(200, {
          items,
          has_more: hasMore,
          offset,
          next_offset: hasMore ? offset + limit : null,
        });
      }
      return jsonResponse(200, { ok: true });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A], requestAdapter: adapter });
    await ctrl.boot();

    assert.equal(ctrl.getSnapshot().memories.length, 20);
    assert.equal(ctrl.getSnapshot().memoriesHasMore, true);
    assert.equal(ctrl.getSnapshot().memoriesNextOffset, 20);

    // Exhaust all remaining pages (20, 40, 60, 80, 100, 120)
    while (ctrl.getSnapshot().memoriesHasMore) {
      await ctrl.loadMoreMemories();
    }

    assert.deepEqual(requestedOffsets, [0, 20, 40, 60, 80, 100, 120]);
    assert.equal(ctrl.getSnapshot().memories.length, 125);
    assert.equal(new Set(ctrl.getSnapshot().memories.map((m) => m.id)).size, 125);
    assert.equal(ctrl.getSnapshot().memoriesHasMore, false);
    assert.equal(ctrl.getSnapshot().memoriesNextOffset, null);

    // Calling loadMoreMemories after exhaustion is a no-op
    await ctrl.loadMoreMemories();
    assert.deepEqual(requestedOffsets, [0, 20, 40, 60, 80, 100, 120]);
  });

  it("resets pagination and drops delayed loadMoreMemories response on query change or target switch", async () => {
    let resolveStaleQueryMore!: (res: RequestAdapterResponse) => void;
    let resolveStaleTargetMore!: (res: RequestAdapterResponse) => void;
    const bridge = new BrowserMockBridge();

    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        return jsonResponse(200, { instance_id: req.baseUrl === TARGET_A.baseUrl ? "ia" : "ib" });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      if (req.path === "/api/memories?limit=20&offset=0" && req.baseUrl === TARGET_A.baseUrl) {
        return jsonResponse(200, {
          items: [{ id: "a:1", kind: "summary", text: "A1", source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
          has_more: true,
          offset: 0,
          next_offset: 20,
        });
      }
      if (req.path === "/api/memories?limit=20&offset=20" && req.baseUrl === TARGET_A.baseUrl) {
        return new Promise<RequestAdapterResponse>((resolve) => {
          resolveStaleQueryMore = resolve;
        });
      }
      if (req.path.startsWith("/api/memories/search?q=alpha&limit=20&offset=0")) {
        return jsonResponse(200, {
          items: [{ id: "q:1", kind: "summary", text: "alpha 1", source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
          has_more: true,
          offset: 0,
          next_offset: 20,
        });
      }
      if (req.path.startsWith("/api/memories/search?q=alpha&limit=20&offset=20")) {
        return new Promise<RequestAdapterResponse>((resolve) => {
          resolveStaleTargetMore = resolve;
        });
      }
      if (req.path === "/api/memories?limit=20&offset=0" && req.baseUrl === TARGET_B.baseUrl) {
        return jsonResponse(200, {
          items: [{ id: "b:1", kind: "summary", text: "B1", source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
          has_more: false,
          offset: 0,
          next_offset: null,
        });
      }
      return jsonResponse(200, { items: [], has_more: false });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A, TARGET_B], requestAdapter: adapter });
    await ctrl.boot();
    assert.equal(ctrl.getSnapshot().memoriesHasMore, true);

    // Start slow loadMoreMemories for initial list, then immediately switch to query "alpha"
    const staleQueryLoad = ctrl.loadMoreMemories();
    assert.equal(ctrl.getSnapshot().memoriesLoadingMore, true);
    await ctrl.loadMemories("alpha");

    assert.equal(ctrl.getSnapshot().memoriesQuery, "alpha");
    assert.deepEqual(ctrl.getSnapshot().memories.map((m) => m.id), ["q:1"]);
    assert.equal(ctrl.getSnapshot().memoriesLoadingMore, false);

    // Delayed response from old query must be dropped
    resolveStaleQueryMore(
      jsonResponse(200, {
        items: [{ id: "stale:q", kind: "summary", text: "stale", source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
        has_more: false,
      }),
    );
    await staleQueryLoad;
    assert.deepEqual(ctrl.getSnapshot().memories.map((m) => m.id), ["q:1"]);

    // Start slow loadMoreMemories for target A search, then switch to target B
    const staleTargetLoad = ctrl.loadMoreMemories();
    await ctrl.switchTarget(TARGET_B.id);

    assert.equal(ctrl.getSnapshot().activeTargetId, TARGET_B.id);
    assert.equal(ctrl.getSnapshot().memoriesHasMore, false);
    assert.equal(ctrl.getSnapshot().memoriesNextOffset, null);
    assert.deepEqual(ctrl.getSnapshot().memories.map((m) => m.id), ["b:1"]);

    resolveStaleTargetMore(
      jsonResponse(200, {
        items: [{ id: "stale:t", kind: "summary", text: "stale target", source: "s", source_kind: "device", time: "2026-12-24T00:00:00Z" }],
        has_more: true,
        next_offset: 40,
      }),
    );
    await staleTargetLoad;
    assert.deepEqual(ctrl.getSnapshot().memories.map((m) => m.id), ["b:1"]);
    assert.equal(ctrl.getSnapshot().memoriesHasMore, false);
  });

  it("maps plugin install_state values gracefully", () => {
    assert.equal(pluginInstallStateLabel("not_installed"), "未安装");
    assert.equal(pluginInstallStateLabel("installed"), "已安装");
    assert.equal(pluginInstallStateLabel("ready"), "就绪");
    assert.equal(pluginInstallStateLabel("running"), "运行中");
    assert.equal(pluginInstallStateLabel("paused"), "已暂停");
    assert.equal(pluginInstallStateLabel("needs_permission"), "需授权");
    assert.equal(pluginInstallStateLabel("missing_dependency"), "缺少依赖");
    assert.equal(pluginInstallStateLabel("error"), "错误");
    assert.equal(pluginInstallStateLabel("custom_state"), "custom_state");
  });
});

describe("Round 5 P0-1 same-target credential and identity isolation", () => {
  it("clears memories, pagination, plugins, and ask history on token A -> B, drops delayed A responses, and does not resurrect A on B -> A", async () => {
    const bridge = new BrowserMockBridge({ initialQueuedClips: 2 });
    bridge.device.credentials.set(TARGET_A.id, "lk_token_A");

    let resolveDelayedAskSuccess!: (res: RequestAdapterResponse) => void;
    let rejectDelayedAskError!: (err: unknown) => void;
    let askMode: "normal" | "delayed_success" | "delayed_error" = "normal";
    const recordedAskPayloads: Array<{ auth: string; body: Record<string, unknown> }> = [];

    const adapter = createFakeAdapter(async (req) => {
      const auth = req.headers?.Authorization ?? "";
      if (req.path === "/api/status") {
        if (!auth) return jsonResponse(401, { code: "token_required", error: "需要令牌" });
        return jsonResponse(200, {
          instance_id: "same-inst-1",
          model_configured: { ask: true, organize: true, summary: true },
        });
      }
      if (req.path.startsWith("/api/memories")) {
        if (auth === "Bearer lk_token_A") {
          return jsonResponse(200, {
            items: [{ id: "m:a-secret", kind: "summary", text: "ADMIN_SECRET_MEM_A", source: "mic", source_kind: "device", time: "2026-12-24T10:00:00Z" }],
            has_more: true,
            offset: 0,
            next_offset: 20,
          });
        }
        if (auth === "Bearer lk_token_B") {
          return jsonResponse(200, {
            items: [{ id: "m:b-safe", kind: "summary", text: "RESTRICTED_MEM_B", source: "mic", source_kind: "device", time: "2026-12-24T11:00:00Z" }],
            has_more: false,
            offset: 0,
            next_offset: null,
          });
        }
        return jsonResponse(401, { code: "token_required", error: "需要令牌" });
      }
      if (req.path === "/api/admin/plugins") {
        if (auth === "Bearer lk_token_A") {
          return jsonResponse(200, {
            components: { insights: { selected: true, enabled: true, installed: true, state: "running" } },
            selected: ["insights"],
            enabled: ["insights"],
            disabled: [],
          });
        }
        if (auth === "Bearer lk_token_B") {
          return jsonResponse(403, { code: "forbidden", error: "无插件权限" });
        }
        return jsonResponse(401, { code: "token_required", error: "需要令牌" });
      }
      if (req.path === "/api/admin/ask") {
        const parsed = JSON.parse(String(req.body ?? "{}")) as Record<string, unknown>;
        recordedAskPayloads.push({ auth, body: parsed });
        if (auth === "Bearer lk_token_A") {
          if (askMode === "delayed_success") {
            return new Promise<RequestAdapterResponse>((resolve) => {
              resolveDelayedAskSuccess = resolve;
            });
          }
          if (askMode === "delayed_error") {
            return new Promise<RequestAdapterResponse>((_, reject) => {
              rejectDelayedAskError = reject;
            });
          }
          return jsonResponse(200, {
            answer: "ADMIN_SECRET_ANSWER_A",
            sources: [{ id: "m:a-secret", kind: "summary", text: "ADMIN_SECRET_MEM_A", source: "mic" }],
            model: "deepseek",
            used_llm: true,
          });
        }
        if (auth === "Bearer lk_token_B") {
          return jsonResponse(200, {
            answer: "RESTRICTED_ANSWER_B",
            sources: [{ id: "m:b-safe", kind: "summary", text: "RESTRICTED_MEM_B", source: "mic" }],
            model: "deepseek",
            used_llm: true,
          });
        }
        return jsonResponse(401, { code: "token_required", error: "需要令牌" });
      }
      return jsonResponse(200, { ok: true });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A], requestAdapter: adapter });
    await ctrl.boot();

    // Token A populates memories, pagination, plugins, and Ask history
    assert.deepEqual(ctrl.getSnapshot().memories.map((m) => m.id), ["m:a-secret"]);
    assert.equal(ctrl.getSnapshot().memoriesHasMore, true);
    assert.ok(ctrl.getSnapshot().plugins.insights);
    const ansA = await ctrl.askQuestion("管理员机密是什么？");
    assert.equal(ansA?.answer, "ADMIN_SECRET_ANSWER_A");
    assert.equal(ctrl.getSnapshot().askEntries.length, 1);

    // Start a delayed Ask under token A, then switch SAME target to token B
    askMode = "delayed_success";
    const delayedAskA = ctrl.askQuestion("延迟回答的问题");
    await ctrl.setTargetToken(TARGET_A.id, "lk_token_B");

    const snapB = ctrl.getSnapshot();
    assert.deepEqual(snapB.memories.map((m) => m.id), ["m:b-safe"]);
    assert.equal(snapB.memoriesHasMore, false);
    assert.equal(snapB.memoriesNextOffset, null);
    assert.deepEqual(snapB.plugins, {});
    assert.equal(snapB.askEntries.length, 0);
    assert.equal(snapB.recorder.queuedClips, 2); // Native recording queue untouched!

    // Resolve delayed Ask from A -> MUST be dropped and never pollute B's UI
    resolveDelayedAskSuccess(
      jsonResponse(200, {
        answer: "LATE_LEAK_FROM_A",
        sources: [{ id: "m:a-secret", kind: "summary", text: "LATE_LEAK_FROM_A", source: "mic" }],
        used_llm: true,
      }),
    );
    const staleResult = await delayedAskA;
    assert.equal(staleResult, null);
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);

    // Ask under token B must NOT include any token A history
    const ansB = await ctrl.askQuestion("普通用户提问");
    assert.equal(ansB?.answer, "RESTRICTED_ANSWER_B");
    const lastBPayload = recordedAskPayloads.filter((p) => p.auth === "Bearer lk_token_B").pop();
    assert.ok(lastBPayload);
    assert.equal(JSON.stringify(lastBPayload.body).includes("ADMIN_SECRET"), false);
    assert.equal(lastBPayload.body.history, undefined);

    // Switch back to token A -> old A Ask history must stay cleared (user decision #1)
    askMode = "normal";
    await ctrl.setTargetToken(TARGET_A.id, "lk_token_A");
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);

    // Delayed error from A settling after switch to B must not overwrite B's askError
    askMode = "delayed_error";
    const delayedErrA = ctrl.askQuestion("会延迟报错的问题");
    await ctrl.setTargetToken(TARGET_A.id, "lk_token_B");
    rejectDelayedAskError(new Error("late network boom from A"));
    assert.equal(await delayedErrA, null);
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);
    assert.equal(ctrl.getSnapshot().askError, null);
  });

  it("clears visible state on token clear, server-side 401 revocation, and same-URL instance change while keeping recording queue", async () => {
    const bridge = new BrowserMockBridge({ initialQueuedClips: 4 });
    bridge.device.credentials.set(TARGET_A.id, "lk_valid");

    let revoked = false;
    let instanceId = "inst-v1";

    const adapter = createFakeAdapter(async (req) => {
      const auth = req.headers?.Authorization ?? "";
      if (revoked || auth !== "Bearer lk_valid") {
        return jsonResponse(401, { code: "token_invalid", error: "令牌已失效" });
      }
      if (req.path === "/api/status") {
        return jsonResponse(200, {
          instance_id: instanceId,
          model_configured: { ask: true, organize: true, summary: true },
        });
      }
      if (req.path.startsWith("/api/memories")) {
        return jsonResponse(200, {
          items: [{ id: `m:${instanceId}`, kind: "summary", text: `DATA_${instanceId}`, source: "mic", source_kind: "device", time: "2026-12-24T12:00:00Z" }],
          has_more: false,
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, {
          components: { insights: { selected: true, enabled: true, installed: true, state: "running" } },
          selected: ["insights"],
          enabled: ["insights"],
          disabled: [],
        });
      }
      if (req.path === "/api/admin/ask") {
        return jsonResponse(200, { answer: `ANS_${instanceId}`, sources: [], used_llm: true });
      }
      return jsonResponse(200, { ok: true });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A], requestAdapter: adapter });
    await ctrl.boot();
    await ctrl.askQuestion("hello");
    assert.equal(ctrl.getSnapshot().memories.length, 1);
    assert.equal(ctrl.getSnapshot().askEntries.length, 1);
    assert.ok(ctrl.getSnapshot().plugins.insights);

    // 1. Server revokes token -> 401 on refresh MUST clear visible memories, askEntries, plugins
    revoked = true;
    await ctrl.refreshBackendData();
    assert.equal(ctrl.getSnapshot().activeTarget.status, "unauthorized");
    assert.equal(ctrl.getSnapshot().memories.length, 0);
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);
    assert.deepEqual(ctrl.getSnapshot().plugins, {});
    assert.equal(ctrl.getSnapshot().recorder.queuedClips, 4);

    // 2. Re-authorize -> loads fresh data again
    revoked = false;
    await ctrl.refreshBackendData();
    assert.equal(ctrl.getSnapshot().activeTarget.status, "online");
    assert.equal(ctrl.getSnapshot().memories[0]?.id, "m:inst-v1");
    await ctrl.askQuestion("again");
    assert.equal(ctrl.getSnapshot().askEntries.length, 1);

    // 3. Same URL switches backend instance_id -> clears old askEntries/cache and loads new instance
    instanceId = "inst-v2";
    await ctrl.refreshBackendData();
    assert.equal(ctrl.getSnapshot().activeTarget.instanceId, "inst-v2");
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);
    assert.equal(ctrl.getSnapshot().memories[0]?.id, "m:inst-v2");

    // 4. Clearing token to empty string clears UI and transitions to unauthorized without losing queue
    await ctrl.setTargetToken(TARGET_A.id, "");
    assert.equal(ctrl.getSnapshot().activeTarget.status, "unauthorized");
    assert.equal(ctrl.getSnapshot().memories.length, 0);
    assert.equal(ctrl.getSnapshot().askEntries.length, 0);
    assert.deepEqual(ctrl.getSnapshot().plugins, {});
    assert.equal(ctrl.getSnapshot().recorder.queuedClips, 4);
  });

  it("changes identityScopeKey on target, instance, and token changes and forwards consent on testLlm", async () => {
    const testPayloads: Array<Record<string, unknown>> = [];
    const bridge = new BrowserMockBridge();
    bridge.device.credentials.set(TARGET_A.id, "lk_a1");
    let instanceId = "inst-1";

    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/status") {
        return jsonResponse(200, {
          instance_id: req.baseUrl === TARGET_A.baseUrl ? instanceId : "inst-b",
        });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {}, selected: [], enabled: [], disabled: [] });
      }
      if (req.path === "/api/admin/llm/test") {
        const body = JSON.parse(String(req.body ?? "{}")) as Record<string, unknown>;
        testPayloads.push(body);
        if (body.base_url && !body.consent) {
          return jsonResponse(400, { code: "consent_required", error: "需要同意" });
        }
        return jsonResponse(200, { ok: true, model: "m-test", reply: "OK" });
      }
      return jsonResponse(200, { items: [], has_more: false });
    });

    const ctrl = new MobileAppController({
      bridge,
      targets: [TARGET_A, TARGET_B],
      requestAdapter: adapter,
    });
    await ctrl.boot();
    const key0 = ctrl.getSnapshot().identityScopeKey;

    // Token change on same target must rotate identityScopeKey
    await ctrl.setTargetToken(TARGET_A.id, "lk_a2");
    const key1 = ctrl.getSnapshot().identityScopeKey;
    assert.notEqual(key1, key0);

    // Instance change on same URL must rotate identityScopeKey
    instanceId = "inst-2";
    await ctrl.refreshBackendData();
    const key2 = ctrl.getSnapshot().identityScopeKey;
    assert.notEqual(key2, key1);

    // Switching target must rotate identityScopeKey
    await ctrl.switchTarget(TARGET_B.id);
    const key3 = ctrl.getSnapshot().identityScopeKey;
    assert.notEqual(key3, key2);

    // testLlm must forward consent verbatim
    const failRes = await ctrl.testLlm({
      provider: "openai",
      base_url: "https://api.example.com/v1",
      model: "m-test",
      consent: false,
    });
    assert.equal(failRes.ok, false);
    assert.equal(testPayloads[0]?.consent, false);

    const okRes = await ctrl.testLlm({
      provider: "openai",
      base_url: "https://api.example.com/v1",
      model: "m-test",
      consent: true,
    });
    assert.equal(okRes.ok, true);
    assert.equal(testPayloads[1]?.consent, true);
  });
});

describe("authorized project tasks", () => {
  it("uses the shared open-task feed and clears stale titles on denial and disconnect", async () => {
    let status = 200;
    const controller = new MobileAppController({
      bridge: new BrowserMockBridge(),
      targets: [TARGET_A],
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/context/list_todos") {
          assert.equal(req.method, "POST");
          assert.equal(JSON.parse(String(req.body)).status, "open");
          return jsonResponse(status, status === 200 ? { items: [{ id: "t1", title: "核对出处" }] } : {});
        }
        if (status === 503) return jsonResponse(503, {});
        if (req.path.startsWith("/api/memories")) {
          return jsonResponse(200, { items: [{ details: { my_todos: ["未授权示例"] } }] });
        }
        return jsonResponse(200, { components: {} });
      }),
    });
    await controller.boot();
    assert.deepEqual(controller.getSnapshot().todos, ["核对出处"]);
    status = 403;
    await controller.refreshBackendData();
    assert.deepEqual(controller.getSnapshot().todos, []);
    assert.equal(controller.getSnapshot().todoState, "denied");
    status = 503;
    await controller.refreshBackendData();
    assert.deepEqual(controller.getSnapshot().todos, []);
    assert.equal(controller.getSnapshot().activeTarget.status, "offline");
  });
});

describe("one-time #pair= remote pairing flow", () => {
  it("previews without consuming or sending local token, claims into remote credentialRef, and preserves local data", async () => {
    const calls: Array<{ url: string; method: string; auth: string | null; pairSecret: string | null }> = [];
    const bridge = new BrowserMockBridge({ initialQueuedClips: 4 });
    bridge.device.credentials.set("local-rust", "local_secret_keep_me");

    const controller = new MobileAppController({
      bridge,
      requestAdapter: createFakeAdapter(async (req) => {
        const headers = new Headers(req.headers);
        calls.push({
          url: `${req.baseUrl}${req.path}`,
          method: req.method,
          auth: headers.get("Authorization"),
          pairSecret: headers.get("X-MemoBaton-Pair-Secret"),
        });
        if (req.path === "/api/pair/preview") {
          return jsonResponse(200, {
            valid: true,
            instance_id: "inst-remote-99",
            purpose: "mobile_client",
            display_name: "家中中心",
            scopes: ["memory:read", "memory:write", "transcript:write"],
            expires_at: "2099-01-01T00:00:00Z",
          });
        }
        if (req.path === "/api/pair/claim") {
          return jsonResponse(200, {
            ok: true,
            token: "claimed_remote_token_xyz",
            instance_id: "inst-remote-99",
            purpose: "mobile_client",
            display_name: "家中中心",
            scopes: ["memory:read", "memory:write", "transcript:write"],
          });
        }
        if (req.path === "/api/status") {
          return jsonResponse(200, { instance_id: "inst-remote-99", model_configured: {} });
        }
        if (req.path.startsWith("/api/memories")) {
          return jsonResponse(200, { items: [], has_more: false });
        }
        if (req.path === "/api/context/list_todos") {
          return jsonResponse(200, { items: [] });
        }
        return jsonResponse(200, { components: {} });
      }),
    });

    const previewRes = await controller.previewPairingUrl("https://home.example/#pair=one_time_secret_123");
    assert.equal(previewRes.ok, true);
    assert.equal(calls[0].url, "https://home.example/api/pair/preview");
    assert.equal(calls[0].auth, null, "must never leak local token during preview");
    assert.equal(calls[0].pairSecret, "one_time_secret_123");
    assert.equal(controller.getSnapshot().pairingPreview?.preview.instance_id, "inst-remote-99");

    const claimRes = await controller.claimPairing({ deviceName: "我的手机" });
    assert.equal(claimRes.ok, true);
    assert.equal(claimRes.targetId, "remote-rust");
    assert.equal(calls[1].url, "https://home.example/api/pair/claim");
    assert.equal(calls[1].auth, null, "must never leak local token during claim");
    assert.equal(bridge.device.credentials.get("remote-rust"), "claimed_remote_token_xyz");
    assert.equal(bridge.device.credentials.get("local-rust"), "local_secret_keep_me");
    assert.equal(controller.getSnapshot().activeTarget.baseUrl, "https://home.example");
    assert.equal(controller.getSnapshot().activeTarget.instanceId, "inst-remote-99");
  });
});

describe("local host auto-refresh and mic permission states", () => {
  it("refreshes localHost and reconnects local-rust on startLocalHost and core-runtime-ready push", async () => {
    let hostRunning = false;
    let authReady = false;
    let instanceId = "";
    let statusCalls = 0;

    const bridge = new AndroidWebViewBridge({
      getState: () =>
        JSON.stringify({
          mode: "local",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: hostRunning,
          local_host_runtime: hostRunning ? "rust" : "none",
          local_auth_ready: authReady,
          instance_id: instanceId,
          recording_state: "idle",
        }),
      checkMicPermission: () => "granted",
      getTargetToken: (id) => (id === "local-rust" && authReady ? "lk_local_fresh" : ""),
      startLocalHost: () =>
        JSON.stringify({
          mode: "local",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: false,
          local_host_runtime: "none",
          local_auth_ready: false,
          instance_id: "",
        }),
      stopLocalHost: () => {
        hostRunning = false;
        return JSON.stringify({
          mode: "local",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: false,
          local_host_runtime: "none",
          local_auth_ready: authReady,
          instance_id: instanceId,
        });
      },
    });

    const controller = new MobileAppController({
      bridge,
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/status") {
          statusCalls += 1;
          if (!hostRunning) {
            return jsonResponse(503, { code: "offline", error: "无法连接到后端" });
          }
          assert.equal(req.headers?.Authorization, "Bearer lk_local_fresh");
          return jsonResponse(200, { instance_id: "9b6f11a4-test", model_configured: {} });
        }
        if (req.path.startsWith("/api/memories")) {
          return jsonResponse(200, { items: [], has_more: false });
        }
        if (req.path === "/api/context/list_todos") {
          return jsonResponse(200, { items: [] });
        }
        return jsonResponse(200, { components: {} });
      }),
    });

    // Before boot(), micPermission is unknown so the recorder cannot show a false warning banner.
    assert.equal(controller.getSnapshot().micPermission, "unknown");
    assert.equal(describeMicPermissionBanner(controller.getSnapshot().micPermission), null);

    await controller.boot();
    assert.equal(controller.getSnapshot().activeTarget.status, "offline");
    assert.equal(controller.getSnapshot().localHost.running, false);
    assert.equal(controller.getSnapshot().localHost.localAuthReady, false);
    assert.equal(controller.getSnapshot().micPermission, "granted");
    const callsAfterBoot = statusCalls;

    // Async startLocalHost returns old stopped state first.
    await controller.startLocalHost();
    assert.equal(controller.getSnapshot().activeTarget.status, "offline");

    // Native service transitions to core-runtime-ready and pushes event.
    hostRunning = true;
    authReady = true;
    instanceId = "9b6f11a4-test";
    await controller.handleNativeStateChange("host_state:core-runtime-ready");

    const readySnap = controller.getSnapshot();
    assert.ok(statusCalls > callsAfterBoot);
    assert.equal(readySnap.localHost.running, true);
    assert.equal(readySnap.localHost.localAuthReady, true);
    assert.equal(readySnap.localHost.instanceId, "9b6f11a4-test");
    assert.equal(readySnap.activeTarget.status, "online");
    assert.equal(readySnap.activeTarget.instanceId, "9b6f11a4-test");
    assert.equal(readySnap.connectionError, null);

    // Stopping host flips active local target cleanly back to offline.
    await controller.stopLocalHost();
    assert.equal(controller.getSnapshot().localHost.running, false);
    assert.equal(controller.getSnapshot().activeTarget.status, "offline");

    controller.dispose();
  });

  it("auto-reconnects when startLocalHost resolves immediately with running=true", async () => {
    let running = false;
    const bridge = new BrowserMockBridge({ initialPermission: "granted", initialLocalHostRunning: false });
    const origStart = bridge.device.backend.startLocalHost;
    bridge.device.backend.startLocalHost = async () => {
      running = true;
      return origStart();
    };

    const controller = new MobileAppController({
      bridge,
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/status") {
          return running
            ? jsonResponse(200, { instance_id: "inst-mock-1", model_configured: {} })
            : jsonResponse(503, { error: "offline" });
        }
        if (req.path.startsWith("/api/memories")) return jsonResponse(200, { items: [] });
        if (req.path === "/api/context/list_todos") return jsonResponse(200, { items: [] });
        return jsonResponse(200, { components: {} });
      }),
    });

    await controller.boot();
    assert.equal(controller.getSnapshot().activeTarget.status, "offline");

    await controller.startLocalHost();
    assert.equal(controller.getSnapshot().localHost.running, true);
    assert.equal(controller.getSnapshot().activeTarget.status, "online");
    controller.dispose();
  });

  it("keeps remote active target isolated when local host pushes core-runtime-ready", async () => {
    let localRunning = false;
    const bridge = new AndroidWebViewBridge({
      getState: () =>
        JSON.stringify({
          mode: "remote",
          active_target_id: "remote-rust",
          loopback_url: "http://127.0.0.1:18766",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: localRunning,
          local_auth_ready: localRunning,
          instance_id: "remote-inst-1",
        }),
      loadTargetsConfig: () =>
        JSON.stringify({
          activeTargetId: "remote-rust",
          targets: [
            {
              id: "local-rust",
              mode: "local",
              runtime: "rust",
              baseUrl: "http://127.0.0.1:8766",
              label: "本地 Memo",
              credentialRef: "local-rust",
              status: "offline",
            },
            {
              id: "remote-rust",
              mode: "remote",
              runtime: "remote",
              baseUrl: "https://remote.example",
              label: "远程 Memo",
              credentialRef: "remote-rust",
              instanceId: "remote-inst-1",
              status: "idle",
            },
          ],
        }),
    });

    let remoteStatusCalls = 0;
    const controller = new MobileAppController({
      bridge,
      requestAdapter: createFakeAdapter(async (req) => {
        assert.equal(req.baseUrl, "https://remote.example");
        if (req.path === "/api/status") {
          remoteStatusCalls += 1;
          return jsonResponse(200, { instance_id: "remote-inst-1", model_configured: {} });
        }
        if (req.path.startsWith("/api/memories")) return jsonResponse(200, { items: [] });
        if (req.path === "/api/context/list_todos") return jsonResponse(200, { items: [] });
        return jsonResponse(200, { components: {} });
      }),
    });

    await controller.boot();
    assert.equal(controller.getSnapshot().activeTargetId, "remote-rust");
    assert.equal(controller.getSnapshot().targets.find((t) => t.mode === "local")?.baseUrl, "http://127.0.0.1:18766");
    const callsBefore = remoteStatusCalls;

    localRunning = true;
    await controller.handleNativeStateChange("host_state:core-runtime-ready");

    assert.equal(controller.getSnapshot().activeTargetId, "remote-rust");
    assert.equal(controller.getSnapshot().localHost.running, true);
    assert.equal(remoteStatusCalls, callsBefore);
    controller.dispose();
  });

  it("distinguishes unknown mic permission from explicit prompt and denied", async () => {
    assert.equal(describeMicPermissionBanner("granted"), null);
    assert.equal(describeMicPermissionBanner("unknown"), null);
    assert.equal(describeMicPermissionBanner("prompt")?.message, "当前状态：尚未授权。开启权限后即可开始录音。");
    assert.equal(describeMicPermissionBanner("denied")?.message, "当前状态：已拒绝。开启权限后即可开始录音。");

    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({ mode: "local", local_host_running: false }),
      checkMicPermission: () => "",
    });
    assert.equal(await bridge.device.permissions.checkMic(), "unknown");

    // A failing checkMic must not block refreshing localHost or recorder state.
    const failingBridge = new BrowserMockBridge({ initialLocalHostRunning: true });
    failingBridge.device.permissions.checkMic = async () => {
      throw new Error("bridge_unavailable");
    };
    const controller = new MobileAppController({
      bridge: failingBridge,
      targets: [TARGET_A],
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/status") return jsonResponse(200, { instance_id: "i1" });
        if (req.path.startsWith("/api/memories")) return jsonResponse(200, { items: [] });
        if (req.path === "/api/context/list_todos") return jsonResponse(200, { items: [] });
        return jsonResponse(200, { components: {} });
      }),
    });
    await controller.boot();
    assert.equal(controller.getSnapshot().micPermission, "unknown");
    assert.equal(controller.getSnapshot().localHost.running, true);
    controller.dispose();
  });
});

describe("Wave 1 Track C P0/P1 fixes and MemoBaton compat", () => {
  it("persists targets BEFORE credentials.set in claimPairing and rolls back on credential failure", async () => {
    const events: string[] = [];
    let failCredSet = false;
    let savedSnapshot = "";
    const bridge = new BrowserMockBridge();
    bridge.device.storage = {
      loadTargets: async () => (savedSnapshot ? JSON.parse(savedSnapshot) : null),
      saveTargets: async (cfg) => {
        events.push(`saveTargets:${cfg.targets.find((t) => t.id === "remote-rust")?.instanceId ?? ""}`);
        savedSnapshot = JSON.stringify(cfg);
      },
    };
    const origSet = bridge.device.credentials.set.bind(bridge.device.credentials);
    bridge.device.credentials.set = (id, tok) => {
      events.push(`credentials.set:${id}`);
      if (failCredSet) {
        throw new Error("keystore_write_failed");
      }
      return origSet(id, tok);
    };

    const controller = new MobileAppController({
      bridge,
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/pair/preview") {
          return jsonResponse(200, {
            valid: true,
            instance_id: "inst-pair-order",
            purpose: "mobile_client",
            display_name: "Order Host",
            scopes: ["memory:read"],
          });
        }
        if (req.path === "/api/pair/claim") {
          return jsonResponse(200, {
            ok: true,
            token: "tok_order_ok",
            instance_id: "inst-pair-order",
            purpose: "mobile_client",
            display_name: "Order Host",
            scopes: ["memory:read"],
          });
        }
        if (req.path === "/api/status") {
          return jsonResponse(200, { instance_id: "inst-pair-order" });
        }
        if (req.path === "/api/context/list_todos") {
          return jsonResponse(200, { items: [] });
        }
        return jsonResponse(200, { items: [], components: {} });
      }),
    });

    // 1. Failure during credentials.set must roll back target descriptor
    failCredSet = true;
    await controller.previewPairingUrl("https://order.example/#pair=pair_secret_order_1");
    const failedClaim = await controller.claimPairing({ deviceName: "Phone" });
    assert.equal(failedClaim.ok, false);
    assert.equal(events[0], "saveTargets:inst-pair-order");
    assert.equal(events[1], "credentials.set:remote-rust");
    assert.equal(events[2], "saveTargets:");
    assert.equal(
      controller.getSnapshot().targets.find((t) => t.id === "remote-rust")?.instanceId,
      null,
    );

    // 2. Successful claim persists target BEFORE credentials.set
    events.length = 0;
    failCredSet = false;
    await controller.previewPairingUrl("https://order.example/#pair=pair_secret_order_2");
    const okClaim = await controller.claimPairing({ deviceName: "Phone" });
    assert.equal(okClaim.ok, true);
    const saveIdx = events.indexOf("saveTargets:inst-pair-order");
    const credIdx = events.indexOf("credentials.set:remote-rust");
    assert.ok(saveIdx >= 0 && credIdx > saveIdx, `expected saveTargets before credentials.set, got ${events}`);
  });

  it("enables hybrid semantic search by default and decodes binary audio proxy responses", async () => {
    const searchPaths: string[] = [];
    const wavBytes = new Uint8Array([0x52, 0x49, 0x46, 0x46, 0x00, 0xff, 0x80, 0x42]);
    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({ mode: "local", loopback_url: "http://127.0.0.1:8766" }),
      proxyRequest: (reqJson) => {
        const parsed = JSON.parse(reqJson) as { path: string };
        if (parsed.path.startsWith("/api/recordings/")) {
          return JSON.stringify({
            status: 200,
            headers: { "content-type": "audio/wav" },
            bodyBase64: true,
            body: Buffer.from(wavBytes).toString("base64"),
          });
        }
        return JSON.stringify({
          status: 200,
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ items: [] }),
        });
      },
    });

    const adapter = createFakeAdapter(async (req) => {
      if (req.path.startsWith("/api/memories/search")) {
        searchPaths.push(req.path);
        return jsonResponse(200, { items: [], has_more: false });
      }
      if (req.path === "/api/admin/plugins") {
        return jsonResponse(200, { components: {} });
      }
      return jsonResponse(200, { instance_id: "i1" });
    });

    const ctrl = new MobileAppController({ bridge, targets: [TARGET_A], requestAdapter: adapter });
    await ctrl.boot();
    await ctrl.loadMemories("语义搜索");
    assert.equal(searchPaths.length, 1);
    assert.match(searchPaths[0]!, /[?&]hybrid=true(?:&|$)/);

    const proxyAdapter = new NativeProxyRequestAdapter(bridge);
    const binRes = await proxyAdapter.request({
      method: "GET",
      baseUrl: "http://127.0.0.1:8766",
      path: "/api/recordings/seg-1/audio",
    });
    const blob = await binRes.blob();
    const roundTripped = new Uint8Array(await blob.arrayBuffer());
    assert.deepEqual(roundTripped, wavBytes);
  });

  it("triggers real native queue drain via triggerSync", async () => {
    let drainCalls = 0;
    let queued = 1;
    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({ mode: "local", recording_state: "idle", recording_queued: queued }),
      triggerQueueDrain: () => {
        drainCalls += 1;
        queued = 0;
        return JSON.stringify({ mode: "local", recording_state: "idle", recording_queued: queued });
      },
    });

    const adapter = createFakeAdapter(async (req) => {
      if (req.path === "/api/admin/plugins") return jsonResponse(200, { components: {} });
      if (req.path === "/api/context/list_todos") return jsonResponse(200, { items: [] });
      return jsonResponse(200, { instance_id: req.baseUrl === TARGET_A.baseUrl ? "ia" : "ib", items: [] });
    });

    const ctrl = new MobileAppController({
      bridge,
      targets: [TARGET_A, TARGET_B],
      requestAdapter: adapter,
    });
    await ctrl.boot();

    await ctrl.triggerSync();
    assert.equal(drainCalls, 1);
    assert.equal(ctrl.getSnapshot().recorder.queuedClips, 0);
  });

  it("keeps demo update manifests out of the mobile application", async () => {
    const fs = await import("node:fs");
    for (const dir of ["../src/", "../../shared/src/", "../../shared/ui/"]) {
      const root = new URL(dir, import.meta.url);
      for (const file of fs.readdirSync(root, { recursive: true, encoding: "utf8" })) {
        if (/\.tsx?$/.test(file))
          assert.doesNotMatch(fs.readFileSync(new URL(file, root), "utf8"), /SAMPLE_MANIFEST|sig-demo-ed25519/, dir + file);
      }
    }
  });
});

describe("Wave 1C first-time local recording flow", () => {
  it("auto-starts local host, waits for localAuthReady, and starts recording on android_webview", async () => {
    let startHostCalls = 0;
    let startRecorderCalls = 0;
    let pollsAfterStart = 0;
    let hostRunning = false;
    let localAuthReady = false;
    let recordingState = "idle";

    const bridge = new AndroidWebViewBridge({
      getState: () => {
        if (startHostCalls > 0 && !localAuthReady) {
          pollsAfterStart += 1;
          if (pollsAfterStart >= 2) {
            hostRunning = true;
            localAuthReady = true;
          }
        }
        return JSON.stringify({
          mode: "local",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: hostRunning,
          local_auth_ready: localAuthReady,
          recording_state: recordingState,
        });
      },
      startLocalHost: () => {
        startHostCalls += 1;
        hostRunning = true;
        return JSON.stringify({
          mode: "local",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: true,
          local_auth_ready: false,
          recording_state: recordingState,
        });
      },
      startRecording: () => {
        startRecorderCalls += 1;
        recordingState = "recording";
        return JSON.stringify({
          mode: "local",
          local_host_running: hostRunning,
          local_auth_ready: localAuthReady,
          recording_state: recordingState,
        });
      },
    });

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_A],
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/admin/plugins") {
          return jsonResponse(200, { components: {} });
        }
        if (req.path === "/api/context/list_todos") {
          return jsonResponse(200, { items: [] });
        }
        return jsonResponse(200, { instance_id: "inst-local-1", items: [] });
      }),
    });

    await controller.boot();
    assert.equal(controller.getSnapshot().localHost.localAuthReady, false);

    await controller.startRecording();
    const snap = controller.getSnapshot();
    assert.equal(startHostCalls, 1);
    assert.equal(startRecorderCalls, 1);
    assert.equal(snap.localHostStarting, false);
    assert.equal(snap.localHost.localAuthReady, true);
    assert.equal(snap.recorder.status, "recording");
    controller.dispose();
  });

  it("does not call startLocalHost when recording in remote mode on android_webview", async () => {
    let startHostCalls = 0;
    let startRecorderCalls = 0;
    let recordingState = "idle";

    const bridge = new AndroidWebViewBridge({
      getState: () =>
        JSON.stringify({
          mode: "remote",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: false,
          local_auth_ready: false,
          recording_state: recordingState,
        }),
      startLocalHost: () => {
        startHostCalls += 1;
        return JSON.stringify({ mode: "local", local_host_running: true, local_auth_ready: true });
      },
      startRecording: () => {
        startRecorderCalls += 1;
        recordingState = "recording";
        return JSON.stringify({ mode: "remote", recording_state: recordingState });
      },
    });

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_B],
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/admin/plugins") {
          return jsonResponse(200, { components: {} });
        }
        return jsonResponse(200, { instance_id: "inst-remote-1", items: [] });
      }),
    });

    await controller.boot();
    await controller.startRecording();
    assert.equal(startHostCalls, 0);
    assert.equal(startRecorderCalls, 1);
    assert.equal(controller.getSnapshot().recorder.status, "recording");
    controller.dispose();
  });

  it("local startRecording triggers POST /api/recordings/prepare non-blockingly even when offline/rejected", async () => {
    let prepareCalls = 0;
    let sawAdminHeader = false;
    let recordingState = "idle";

    const bridge = new BrowserMockBridge({
      initialPermission: "granted",
      initialLocalHostRunning: true,
    });
    const origStart = bridge.device.recorder.start;
    bridge.device.recorder.start = async () => {
      recordingState = "recording";
      return origStart();
    };

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_A],
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/recordings/prepare" && req.method === "POST") {
          prepareCalls += 1;
          sawAdminHeader = Boolean(req.headers?.["X-MemoBaton-Admin"]);
          throw new Error("network offline");
        }
        if (req.path === "/api/admin/plugins") {
          return jsonResponse(200, { components: {} });
        }
        return jsonResponse(200, { instance_id: "inst-local-prep", items: [] });
      }),
    });

    await controller.boot();
    await controller.startRecording();
    await new Promise((resolve) => setTimeout(resolve, 0));

    assert.equal(recordingState, "recording");
    assert.equal(controller.getSnapshot().recorder.status, "recording");
    assert.equal(prepareCalls, 1);
    assert.equal(sawAdminHeader, false);
    controller.dispose();
  });

  it("remote startRecording triggers POST /api/recordings/prepare without starting local host", async () => {
    let startHostCalls = 0;
    let prepareCalls = 0;
    let sawAdminHeader = false;
    let recordingState = "idle";

    const bridge = new AndroidWebViewBridge({
      getState: () =>
        JSON.stringify({
          mode: "remote",
          local_runtime: "rust",
          rust_server_available: true,
          local_host_running: false,
          local_auth_ready: false,
          recording_state: recordingState,
        }),
      startLocalHost: () => {
        startHostCalls += 1;
        return JSON.stringify({ mode: "local", local_host_running: true, local_auth_ready: true });
      },
      startRecording: () => {
        recordingState = "recording";
        return JSON.stringify({ mode: "remote", recording_state: recordingState });
      },
    });

    const controller = new MobileAppController({
      bridge,
      targets: [TARGET_B],
      requestAdapter: createFakeAdapter(async (req) => {
        if (req.path === "/api/recordings/prepare" && req.method === "POST") {
          prepareCalls += 1;
          sawAdminHeader = Boolean(req.headers?.["X-MemoBaton-Admin"]);
          return jsonResponse(200, {
            ok: true,
            recording_ready: true,
            transcription_enabled: true,
            voiceprint_enabled: false,
            asr_ready: false,
            voiceprint_ready: false,
            preparing: true,
          });
        }
        if (req.path === "/api/admin/plugins") {
          return jsonResponse(200, { components: {} });
        }
        return jsonResponse(200, { instance_id: "inst-remote-prep", items: [] });
      }),
    });

    await controller.boot();
    await controller.startRecording();
    await new Promise((resolve) => setTimeout(resolve, 0));

    assert.equal(startHostCalls, 0);
    assert.equal(prepareCalls, 1);
    assert.equal(sawAdminHeader, false);
    assert.equal(controller.getSnapshot().recorder.status, "recording");
    controller.dispose();
  });
});

it("keeps each original recording grant across A, B, restart, new A and explicit return", async () => {
  const storage = createMapStorage();
  let next = 0;
  const requestAdapter = createFakeAdapter(async req => {
    const grant = {
      instance_id: req.baseUrl === "https://a.example" ? "inst-a" : "inst-b",
      purpose: "mobile_client",
      display_name: "相同名称",
      scopes: ["memory:read", "transcript:write", "device:management"],
    };
    if (req.path === "/api/pair/preview") return jsonResponse(200, {...grant, valid:true});
    if (req.path === "/api/pair/claim") return jsonResponse(200, {...grant, ok:true, token:"credential-" + ++next});
    return jsonResponse(200, {...grant, items:[], components:{}});
  });
  async function boot() {
    const bridge = new BrowserMockBridge({storage, initialQueuedClips:1});
    const ctrl = new MobileAppController({bridge, requestAdapter, loadPageData:false});
    await ctrl.boot();
    return ctrl;
  }
  let ctrl = await boot();
  async function pair(host:string) {
    assert((await ctrl.previewPairingUrl("https://" + host + ".example/#pair=test_pairing_key" + next)).ok);
    const inFlight = ctrl.claimPairing();
    assert.equal((await ctrl.switchTarget("local-rust", {force:true})).switched, false);
    const result = await inFlight;
    assert(result.ok && result.targetId);
    return result.targetId;
  }
  const first = await pair("a");
  const other = await pair("b");
  assert.notEqual(first, other);
  ctrl = await boot();
  assert.equal(ctrl.getSnapshot().activeTargetId,other);
  const second = await pair("a");
  assert.notEqual(second,first);
  ctrl = await boot();
  assert.equal(ctrl.getSnapshot().activeTargetId, second);
  assert.equal(ctrl.device.credentials.get(first),"credential-1");
  assert.equal(ctrl.device.credentials.get(other),"credential-2");
  assert.equal(ctrl.device.credentials.get(second),"credential-3");
  const targets = ctrl.getSnapshot().targets;
  const labels = [first, other, second].map(id => pairingSuffix(targets, id));
  assert.equal(new Set(labels).size, 3);
  assert(!labels.includes(""));
  assert.equal(pairingSuffix(targets, "local-rust"), "");
  const saved = targets.find(t=>t.id===first)!;
  await ctrl.checkRemoteCenter(saved);
  assert((await ctrl.switchTarget(first,{force:true})).switched);
  ctrl = await boot();
  assert.equal(ctrl.getSnapshot().activeTargetId,first);
  assert.equal(ctrl.getSnapshot().activeTarget.credentialRef,first);
  assert.equal(pairingSuffix(ctrl.getSnapshot().targets, first), labels[0]);
  assert.equal(next,3);
  assert(!storage.getItem("memobaton_targets_v1")?.includes("credential-"));

  // While recording on `first`, unconnected remote `other` CAN be removed,
  // while active/recording hub `first` and local hub `local-rust` remain blocked.
  await ctrl.requestMicPermission();
  await ctrl.startRecording();
  assert.equal(ctrl.getSnapshot().recorder.status, "recording");
  assert.equal((await ctrl.removeTarget(first)).removed, false);
  assert.equal((await ctrl.removeTarget("local-rust")).removed, false);
  const rmWhileRec = await ctrl.removeTarget(other);
  assert.equal(rmWhileRec.removed, true);
  assert.equal(rmWhileRec.switchedTo, undefined);
  assert.ok(!ctrl.device.credentials.get(other));
  assert(!ctrl.getSnapshot().targets.some(t => t.id === other));
  await ctrl.stopRecording();

  // removeTarget: refuses local hub, deletes inactive remote, deletes active remote falling back to local
  assert.equal((await ctrl.removeTarget("local-rust")).removed, false);
  const rmInactive = await ctrl.removeTarget(second);
  assert.equal(rmInactive.removed, true);
  assert.equal(rmInactive.switchedTo, undefined);
  assert.ok(!ctrl.device.credentials.get(second));
  assert(!ctrl.getSnapshot().targets.some(t => t.id === second));
  assert.equal(ctrl.getSnapshot().activeTargetId, first);

  const rmActive = await ctrl.removeTarget(first);
  assert.equal(rmActive.removed, true);
  assert.equal(rmActive.switchedTo, "local-rust");
  assert.ok(!ctrl.device.credentials.get(first));
  assert.equal(ctrl.getSnapshot().activeTargetId, "local-rust");
  assert(!ctrl.getSnapshot().targets.some(t => t.id === first));
});
