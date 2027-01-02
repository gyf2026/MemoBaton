import assert from "node:assert/strict";
import test from "node:test";
import {
  buildAgentSetupUrl,
  filterGroupCenterAddresses,
  isAgentGrant,
  MemoBatonClient,
  MemoryCredentialStore,
  parseAgentSetupHash,
  parseCenterInviteLink,
} from "../src/index.ts";

test("parseCenterInviteLink accepts valid HTTPS and LAN HTTP invites and rejects malformed URLs", () => {
  const secret = "A".repeat(43);
  const pub = "ab".repeat(32);
  const lan = parseCenterInviteLink(`http://192.168.1.20:8766/#center-invite=inv-123.${secret}.${pub}`);
  assert.deepEqual(lan, {
    baseUrl: "http://192.168.1.20:8766",
    inviteId: "inv-123",
    secret,
    issuerPubKey: pub,
  });

  const https = parseCenterInviteLink(`https://hub.example.com#center-invite=inv-456.${secret}.${pub.toUpperCase()}`);
  assert.equal(https?.baseUrl, "https://hub.example.com");
  assert.equal(https?.issuerPubKey, pub);

  assert.equal(parseCenterInviteLink(`http://192.168.1.20:8766/#pair=${secret}`), null);
  assert.equal(parseCenterInviteLink(`http://evil.example.com/#center-invite=inv-1.${secret}.${pub}`), null);
  assert.equal(parseCenterInviteLink(`https://hub.example.com/#center-invite=inv-1.short.${pub}`), null);
  assert.equal(parseCenterInviteLink(`https://hub.example.com/#center-invite=inv-1.${secret}.deadbeef`), null);
});

test("MemoBatonClient center routes send X-MemoBaton-Admin on writes", async () => {
  const calls = [];
  const adapter = {
    async request(input) {
      calls.push(input);
      const body = JSON.stringify({ ok: true, results: [] });
      return {
        ok: true,
        status: 200,
        headers: new Headers({ "content-type": "application/json" }),
        async json() { return JSON.parse(body); },
        async text() { return body; },
        async blob() { return new Blob([body]); },
        body: null,
      };
    },
  };
  const creds = new MemoryCredentialStore();
  await creds.set("cred-1", "lk_owner_test");
  const client = new MemoBatonClient({
    target: {
      id: "hub-1",
      mode: "local",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:8766",
      label: "Local",
      credentialRef: "cred-1",
      status: "online",
    },
    requestAdapter: adapter,
    credentialStore: creds,
  });

  await client.getCentersStatus();
  await client.createCenterInvite({ base_url: "http://192.168.1.20:8766", display_name: "Mac" });
  await client.previewCenterInvite("http://192.168.1.20:8766#center-invite=x");
  await client.joinCenterGroup({ url: "http://192.168.1.20:8766#center-invite=x" });
  await client.syncCenterNow();
  await client.updateCenterMemberAddresses("m1", ["http://192.168.1.21:8766"]);
  await client.removeCenterMember("m1");
  await client.setDesktopLanAccess(true);

  assert.equal(calls[0].method, "GET");
  assert.ok(calls[0].path.endsWith("/api/admin/centers"));
  for (let i = 1; i < calls.length; i++) {
    assert.equal(calls[i].headers["X-MemoBaton-Admin"], "1", `expected admin header on call ${i} (${calls[i].path})`);
  }
  assert.ok(calls[7].path.endsWith("/api/admin/network/lan-access"));
});

test("group center address filtering distinguishes tailscale_private from tailscale_funnel for cloud agents", () => {
  const gc = {
    instance_id: "hub-b",
    display_name: "Hub B",
    is_local: false,
    online: true,
    addresses: [
      { url: "http://127.0.0.1:8766", kind: "loopback" },
      { url: "http://192.168.1.20:8766", kind: "lan_http" },
      { url: "https://priv.tailnet.ts.net", kind: "tailscale_private" },
      { url: "https://fun.tailnet.ts.net", kind: "tailscale_funnel" },
      { url: "https://hub.example.com", kind: "public_https" },
    ],
  };
  const cloudAllowed = filterGroupCenterAddresses(gc, true);
  const remoteAllowed = filterGroupCenterAddresses(gc, false);
  assert.deepEqual(
    cloudAllowed.map((a) => a.url),
    ["https://fun.tailnet.ts.net", "https://hub.example.com"],
  );
  assert.deepEqual(
    remoteAllowed.map((a) => a.url),
    [
      "http://192.168.1.20:8766",
      "https://priv.tailnet.ts.net",
      "https://fun.tailnet.ts.net",
      "https://hub.example.com",
    ],
  );
});

test("buildAgentSetupUrl and parseAgentSetupHash round-trip non-sensitive intent", () => {
  assert.equal(
    buildAgentSetupUrl("https://hub-b.example.com/", "cloud"),
    "https://hub-b.example.com/#agent-setup=cloud",
  );
  assert.equal(
    buildAgentSetupUrl("https://hub-b.example.com", "remote", "agent-uuid-1"),
    "https://hub-b.example.com/#agent-setup=remote&agent_id=agent-uuid-1",
  );
  assert.deepEqual(parseAgentSetupHash("#agent-setup=cloud"), { route: "cloud" });
  assert.deepEqual(parseAgentSetupHash("#agent-setup=remote&agent_id=agent-uuid-1"), {
    route: "remote",
    agentId: "agent-uuid-1",
  });
  assert.equal(parseAgentSetupHash("#agent-setup=invalid"), null);
  assert.equal(parseAgentSetupHash("#pair=secret"), null);
});

test("MemoBatonClient group agent routes send X-MemoBaton-Admin on writes", async () => {
  const seen = [];
  const creds = new MemoryCredentialStore();
  await creds.set("hub-a", "lk_owner");
  const client = new MemoBatonClient({
    target: {
      id: "hub-a",
      credentialRef: "hub-a",
      mode: "local",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:18766",
      label: "Hub A",
      status: "online",
    },
    credentialStore: creds,
    requestAdapter: {
      async request(input) {
        seen.push({ method: input.method, path: input.path, admin: input.headers?.["X-MemoBaton-Admin"] });
        const body = JSON.stringify({ ok: true, joined: true, agents: [] });
        return {
          ok: true,
          status: 200,
          headers: new Headers({ "content-type": "application/json" }),
          async json() { return JSON.parse(body); },
          async text() { return body; },
          async blob() { return new Blob([body]); },
          body: null,
        };
      },
    },
  });
  await client.listGroupAgents();
  await client.updateGroupAgent("ag-1", { status: "paused" });
  await client.revokeGroupAgentAttachment("ag-1", "att-1");
  await client.revokeGroupAgent("ag-1");
  assert.deepEqual(seen, [
    { method: "GET", path: "/api/admin/centers/agents", admin: undefined },
    { method: "PATCH", path: "/api/admin/centers/agents/ag-1", admin: "1" },
    { method: "DELETE", path: "/api/admin/centers/agents/ag-1/attachments/att-1", admin: "1" },
    { method: "DELETE", path: "/api/admin/centers/agents/ag-1", admin: "1" },
  ]);
});

test("isAgentGrant excludes internal center:exchange credentials", () => {
  assert.equal(isAgentGrant({ scopes: ["center:exchange"], client: "center-member", via: "center_intro" }), false);
  assert.equal(isAgentGrant({ scopes: ["center:exchange"], client: "mcp", via: "admin-api" }), false);
  assert.equal(isAgentGrant({ scopes: ["project:read"], client: "mcp", via: "admin-api" }), true);
});
