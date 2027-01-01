import assert from "node:assert/strict";
import { test } from "node:test";
import { AndroidWebViewBridge } from "../src/bridge/nativeBridge.ts";

test("native proxy handles concurrent replies, aborts and ignores stale events", async () => {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "window");
  const events = new EventTarget();
  Object.defineProperty(globalThis, "window", { configurable: true, value: events });
  try {
    const ids: string[] = [];
    const bridge = new AndroidWebViewBridge({
      proxyRequestAsync(id, json) {
        assert.equal(JSON.parse(json).url, "https://center.example/api/instance");
        ids.push(id);
      },
      proxyRequest() {
        throw Error("synchronous fallback should not run");
      },
    });
    const options = { boundBaseUrl: "https://center.example", path: "/api/instance" };
    const a = bridge.device.request!(options);
    const b = bridge.device.request!(options);
    const controller = new AbortController();
    const cancelled = bridge.device.request!({ ...options, signal: controller.signal });
    controller.abort();
    await assert.rejects(cancelled, { name: "AbortError" });
    assert.equal(new Set(ids).size, 3);
    function send(id: string, body: string) {
      const result = JSON.stringify({ status: 200, body });
      events.dispatchEvent(new CustomEvent("memobaton:proxy", { detail: { id, result } }));
    }
    send(ids[2], "stale");
    send(ids[1], "b");
    send(ids[0], "a");
    assert.equal((await a).body, "a");
    assert.equal((await b).body, "b");
    await assert.rejects(bridge.device.request!({ ...options, signal: controller.signal }), { name: "AbortError" });
    assert.equal(ids.length, 3);
  } finally {
    if (previous) Object.defineProperty(globalThis, "window", previous);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

test("native proxy refuses to send a credential when the native transport is unavailable", async () => {
  const bridge = new AndroidWebViewBridge({});
  await assert.rejects(bridge.device.request!({
    boundBaseUrl: "https://center.example", path: "/api/instance",
    headers: { Authorization: "Bearer test" },
  }), /native_proxy_unavailable/);
});

test("a failed Android credential or target write is surfaced to the pairing flow", async () => {
  const bridge = new AndroidWebViewBridge({ saveTargetsConfig: () => "", setTargetToken: () => "" });
  assert.throws(() => bridge.device.credentials.set("remote-rust", "test"), /凭据/);
  await assert.rejects(
    bridge.device.storage!.saveTargets({ activeTargetId: "remote-rust", targets: [] }),
    /保存连接目标/,
  );
});

test("WebView reports microphone silence only while actually capturing", async () => {
  let status = "recording";
  const bridge = new AndroidWebViewBridge({
    getState: () => JSON.stringify({ recording_state: status, recording_silenced: true }),
  });
  assert.equal((await bridge.device.recorder.getState()).silenced, true);
  status = "paused";
  assert.equal((await bridge.device.recorder.getState()).silenced, false);
});

test("Android permits private LAN HTTP but blocks public and cross-origin requests before dispatch", async () => {
  const sent: string[] = [];
  const bridge = new AndroidWebViewBridge({
    proxyRequest(json) {
      sent.push(JSON.parse(json).url);
      return JSON.stringify({status:200, body:"{}"});
    }
  });
  const base = "http://192.168.31.146:8766";
  await bridge.device.request!({boundBaseUrl:base,path:"/api/instance"});
  for (const [boundBaseUrl,path] of [
    ["http://192.168.0.1.invalid", "/api/instance"],
    ["http://203.0.113.1", "/api/instance"],
    [base,"http://192.168.31.147:8766/api/instance"]
  ]) await assert.rejects(bridge.device.request!({boundBaseUrl,path}));
  assert.deepEqual(sent,[base + "/api/instance"]);
});
