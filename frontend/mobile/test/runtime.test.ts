import { it } from "node:test";
import assert from "node:assert/strict";
import { createNativeBridge, BrowserMockBridge } from "../src/bridge/nativeBridge.ts";
import { MobileAppController } from "../src/state/appController.ts";
import { matchesPreview, parsePairingLink } from "../src/sdk/index.ts";

it("browser never falls through to simulated Android capabilities", () => {
  assert.equal(createNativeBridge({}), null);
  assert.equal(createNativeBridge({ memobatonAndroid: {} }), null);
});
it("bare Android fragments cannot be forwarded to an existing remote", async () => {
  const bridge = new BrowserMockBridge();
  let called = false;
  const c = new MobileAppController({
    bridge,
    targets: [
      {
        id: "saved",
        credentialRef: "saved",
        mode: "remote",
        runtime: "remote",
        label: "saved",
        baseUrl: "https://saved.invalid",
        status: "idle",
      },
    ],
    requestAdapter: {
      async request() {
        called = true;
        throw Error("unexpected request");
      },
    },
  });
  assert.equal((await c.previewPairingUrl("#pair=do_not_send")).ok, false);
  assert.equal(called, false);
  assert.equal(
    parsePairingLink("https://service.invalid/prefix/mobile/#pair=pairing123")?.baseUrl,
    "https://service.invalid/prefix",
  );
  c.dispose();
});
it("device boot validates the instance without requesting dashboard data or accepting a replacement", async () => {
  const bridge = new BrowserMockBridge();
  const paths: string[] = [];
  const c = new MobileAppController({
    bridge,
    loadPageData: false,
    targets: [
      {
        id: "saved",
        credentialRef: "saved",
        instanceId: "old",
        mode: "remote",
        runtime: "remote",
        label: "saved",
        baseUrl: "https://saved.invalid",
        status: "idle",
      },
    ],
    requestAdapter: {
      async request(input) {
        paths.push(input.path);
        return Response.json({ instance_id: "new" });
      },
    },
  });
  await c.boot();
  assert.deepEqual(paths, ["/api/instance"]);
  assert.equal(c.getSnapshot().lastErrorStatus, 409);
  assert.equal(c.getSnapshot().activeTarget.instanceId, "old");
  c.dispose();
});

it("checks the pairing receipt against the confirmed grant before saving credentials", () => {
  const preview = {
    valid: true,
    instance_id: "a",
    purpose: "device_record",
    scopes: ["record"],
    allowed_sources: ["x"],
  };
  const result = { ...preview, ok: true, token: "secret" };
  assert.equal(matchesPreview(preview, result), true);
  for (const change of [
    { instance_id: "b" },
    { purpose: "mobile_client" },
    { scopes: ["owner"] },
    { allowed_sources: null },
    { token: " " },
  ])
    assert.equal(matchesPreview(preview, { ...result, ...change }), false);
});
