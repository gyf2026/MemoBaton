import assert from "node:assert/strict";
import test from "node:test";
import { computeRevisionDiff, hasVisibleRevision } from "../src/revisionDiff.ts";

function reconstructRevised(ops) {
  return ops.filter((op) => op.kind !== "del").map((op) => op.text).join("");
}

test("pure punctuation addition is silent", () => {
  const raw = "今天开会我们讨论了方案";
  const revised = "今天开会，我们讨论了方案。";
  assert.equal(hasVisibleRevision(raw, revised), false);
  const ops = computeRevisionDiff(raw, revised);
  assert.deepEqual(ops, [{ kind: "equal", text: revised }]);
  assert.equal(reconstructRevised(ops), revised);
});

test("punctuation removal and punctuation-to-punctuation change are silent", () => {
  const raw1 = "你好，世界！";
  const rev1 = "你好世界";
  assert.equal(hasVisibleRevision(raw1, rev1), false);
  assert.deepEqual(computeRevisionDiff(raw1, rev1), [{ kind: "equal", text: rev1 }]);

  const raw2 = "你好,世界;继续吗? \"是的\" (测试).";
  const rev2 = "你好，世界；继续吗？“是的”（测试）。";
  assert.equal(hasVisibleRevision(raw2, rev2), false);
  assert.deepEqual(computeRevisionDiff(raw2, rev2), [{ kind: "equal", text: rev2 }]);

  const raw3 = "——……，。";
  const rev3 = "！？【】";
  assert.equal(hasVisibleRevision(raw3, rev3), false);
  assert.deepEqual(computeRevisionDiff(raw3, rev3), [{ kind: "equal", text: rev3 }]);
});

test("CJK typo correction emits minimal del/ins ops", () => {
  const raw = "今天张山说了放案";
  const revised = "今天张三说了方案";
  assert.equal(hasVisibleRevision(raw, revised), true);
  const ops = computeRevisionDiff(raw, revised);
  assert.equal(reconstructRevised(ops), revised);
  assert.deepEqual(ops, [
    { kind: "equal", text: "今天张" },
    { kind: "del", text: "山" },
    { kind: "ins", text: "三" },
    { kind: "equal", text: "说了" },
    { kind: "del", text: "放" },
    { kind: "ins", text: "方" },
    { kind: "equal", text: "案" },
  ]);
});

test("stutter deletion removes repeated characters without markup noise", () => {
  const raw = "我我我觉得这个很好";
  const revised = "我觉得这个很好。";
  assert.equal(hasVisibleRevision(raw, revised), true);
  const ops = computeRevisionDiff(raw, revised);
  assert.equal(reconstructRevised(ops), revised);
  assert.deepEqual(
    ops.filter((op) => op.kind === "del"),
    [{ kind: "del", text: "我我" }],
  );
  assert.equal(ops.some((op) => op.kind === "ins"), false);
});

test("mixed punctuation and text edit applies punctuation silently while marking text edit", () => {
  const raw = "我觉得这个放案可以执行";
  const revised = "我觉得，这个方案可以执行。";
  assert.equal(hasVisibleRevision(raw, revised), true);
  const ops = computeRevisionDiff(raw, revised);
  assert.equal(reconstructRevised(ops), revised);
  assert.deepEqual(ops, [
    { kind: "equal", text: "我觉得，这个" },
    { kind: "del", text: "放" },
    { kind: "ins", text: "方" },
    { kind: "equal", text: "案可以执行。" },
  ]);
});

test("English word edit treats words as units and preserves punctuation silently", () => {
  const raw = "we use react native today";
  const revised = "we use vite native today.";
  assert.equal(hasVisibleRevision(raw, revised), true);
  const ops = computeRevisionDiff(raw, revised);
  assert.equal(reconstructRevised(ops), revised);
  assert.deepEqual(ops, [
    { kind: "equal", text: "we use " },
    { kind: "del", text: "react" },
    { kind: "ins", text: "vite" },
    { kind: "equal", text: " native today." },
  ]);
});

test("percentage symbol changes are treated as visible edits", () => {
  const raw = "增长了10";
  const revised = "增长了10%";
  assert.equal(hasVisibleRevision(raw, revised), true);
  const ops = computeRevisionDiff(raw, revised);
  assert.equal(reconstructRevised(ops), revised);
  assert.deepEqual(ops, [
    { kind: "equal", text: "增长了" },
    { kind: "del", text: "10" },
    { kind: "ins", text: "10%" },
  ]);
});

test("empty and identical edge cases", () => {
  assert.equal(hasVisibleRevision("", ""), false);
  assert.deepEqual(computeRevisionDiff("", ""), []);
  assert.equal(hasVisibleRevision("测试", "测试"), false);
  assert.deepEqual(computeRevisionDiff("测试", "测试"), [{ kind: "equal", text: "测试" }]);
  assert.equal(hasVisibleRevision("", "你好。"), true);
  assert.deepEqual(computeRevisionDiff("", "你好。"), [{ kind: "ins", text: "你好" }, { kind: "equal", text: "。" }]);
  assert.equal(hasVisibleRevision("你好", ""), true);
  assert.deepEqual(computeRevisionDiff("你好", ""), [{ kind: "del", text: "你好" }]);
});

test("SDK stage 3/4 methods call expected endpoints and headers", async () => {
  const { MemophinClient, MemoryCredentialStore } = await import("../src/index.ts");
  const calls = [];
  const credentials = new MemoryCredentialStore();
  credentials.set("local", "tok-test-123");
  const client = new MemophinClient({
    target: {
      id: "local",
      credentialRef: "local",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:8765/",
      label: "Local",
      status: "connected",
      instanceId: "inst-1",
    },
    credentialStore: credentials,
    requestAdapter: {
      async request(input) {
        calls.push(input);
        const targetPath = input.path ?? input.url ?? "";
        const payload = targetPath.endsWith("/recent-focus")
          ? { updated_at: "2026-12-30T00:00:00Z", items: [] }
          : { items: [] };
        return {
          status: 200,
          ok: true,
          headers: new Headers({ "content-type": "application/json" }),
          text: async () => JSON.stringify(payload),
          json: async () => payload,
        };
      },
    },
  });

  assert.equal(
    client.getSegmentAudioUrl(99),
    "http://127.0.0.1:8765/api/segments/99/audio",
  );

  await client.listPeople();
  await client.upsertPerson({ name: "张三", aliases: ["老张"], note: "PM" });
  await client.deletePerson(1);
  await client.listGlossary();
  await client.upsertGlossary({ term: "MemoBaton", aliases: ["备忘棒"], note: "产品名" });
  await client.deleteGlossary(2);
  await client.getRecentFocus();
  await client.getCommitmentReviews();
  await client.triggerOrganizeReview();

  const summary = calls.map((c) => [c.method, c.path, c.headers?.["X-MemoBaton-Admin"] ?? ""]);
  assert.deepEqual(summary, [
    ["GET", "/api/admin/people", ""],
    ["PUT", "/api/admin/people", "1"],
    ["DELETE", "/api/admin/people/1", "1"],
    ["GET", "/api/admin/glossary", ""],
    ["PUT", "/api/admin/glossary", "1"],
    ["DELETE", "/api/admin/glossary/2", "1"],
    ["GET", "/api/memories/recent-focus", ""],
    ["GET", "/api/commitments/reviews", ""],
    ["POST", "/api/admin/organize/review", "1"],
  ]);
});

test("numeric signs/decimals/ranges and English deletion spaces are preserved", () => {
  assert.equal(hasVisibleRevision("-5", "5"), true);
  assert.equal(hasVisibleRevision("3-5天", "3.5天"), true);
  assert.equal(hasVisibleRevision("-10%", "10%"), true);
  assert.equal(hasVisibleRevision("一共3.", "一共3。"), false);
  assert.equal(hasVisibleRevision("1. 讨论", "1、讨论"), false);
  assert.equal(hasVisibleRevision("3.5天", "3.8天"), true);

  const ops = computeRevisionDiff("foo bar baz", "qux");
  const delText = ops
    .filter((op) => op.kind === "del")
    .map((op) => op.text)
    .join("");
  assert.equal(delText, "foo bar baz");
});

test("segmentAudioWindow fetches stitched segment WAV with Bearer auth", async () => {
  const { MemophinClient, MemoryCredentialStore } = await import("../src/index.ts");
  const seen = [];
  const wav = new Uint8Array(44 + 3200);
  const credentials = new MemoryCredentialStore();
  credentials.set("local", "tok-seg-123");
  const client = new MemophinClient({
    target: {
      id: "local",
      credentialRef: "local",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:8765/",
      label: "Local",
      status: "connected",
      instanceId: "inst-1",
    },
    credentialStore: credentials,
    requestAdapter: {
      async request(input) {
        seen.push(input);
        return {
          status: 200,
          ok: true,
          headers: new Headers({ "content-type": "audio/wav" }),
          blob: async () => new Blob([wav], { type: "audio/wav" }),
          text: async () => "",
          json: async () => ({}),
        };
      },
    },
  });
  const win = await client.segmentAudioWindow(99, new AbortController().signal);
  assert.equal(seen.length, 1);
  assert.equal(seen[0].path, "/api/segments/99/audio");
  assert.equal(seen[0].headers?.Authorization, "Bearer tok-seg-123");
  assert.equal(seen[0].headers?.Range, "bytes=0-4095");
  assert.equal(win.start, 0);
  assert.ok(win.duration > 0);
});
