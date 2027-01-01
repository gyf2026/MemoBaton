import test from "node:test";
import assert from "node:assert/strict";
import { visibleData, canEditProject, resultTime, hiddenCaptions } from "../src/conversations/visibility.ts";

const ai = ["list_agent_conversations", "list_project_history"];
test("project readers cannot open unscoped recording or memory feeds", () => {
  assert.deepEqual(visibleData({ scopes: ["project:x", "memory:read"], allowed_tools: ai }), {
    ai: true,
    todo: false,
    segment: false,
    memory: false,
  });
  assert.deepEqual(visibleData({ scopes: ["transcript:read"], allowed_tools: ["get_transcripts"] }), {
    ai: false,
    todo: false,
    segment: true,
    memory: false,
  });
});

test("management pairing reads allowed business data and project changes require write scope", () => {
  const scopes = ["owner"];
  assert.deepEqual(visibleData({ scopes, allowed_tools: [...ai, "get_transcripts", "list_todos"] }), {
    ai: true,
    todo: true,
    segment: true,
    memory: true,
  });
  assert.deepEqual(visibleData({ scopes: ["activity:read"], allowed_tools: [...ai, "list_todos", "search_memories"] }), {
    ai: true,
    todo: true,
    segment: false,
    memory: true,
  });
  assert.equal(canEditProject(scopes, "x"), true);
  assert.equal(canEditProject(["project:write"], "x"), true);
  assert.equal(canEditProject(["project:write"], "y"), true);
  assert.equal(canEditProject(["project:read"], "x"), false);
  assert.equal(canEditProject(["admin"], "x"), false);
  assert.equal(canEditProject(["memory:write"], "x"), false);
});

test("search shows local event and processing times, only recording time for transcript hits", () => {
  const time = new Date(2024, 0, 2, 12, 34).toISOString();
  const created_at = new Date(2024, 0, 3, 5, 1).toISOString();
  const summary = resultTime({
    kind: "scene",
    source: "phone",
    time: created_at,
    covers_from: time,
    created_at,
  });
  assert.match(summary, /发生 2024-01-02 12:34 · 整理 2024-01-03 05:01/);
  const raw = resultTime({ kind: "segment", source: "phone", time, created_at });
  assert.match(raw, /录音 2024-01-02 12:34/);
  assert.doesNotMatch(raw, /T\d\d:|整理|05:01/);
  assert.doesNotMatch(resultTime({ kind: "scene", source: "phone", time, covers_from: time }), /整理/);
});

test("hidden task captions re-resolve duplicate titles against current projects and clear after loss of access", () => {
  const tasks = [
    { id: "1", status: "open", title: "发布", project_id: "album" },
    { id: "2", status: "done", title: "发布" },
  ];
  const map = hiddenCaptions(tasks, [{ id: "album", display_name: "相册" }]);
  assert.equal(map.get("task:1"), "发布 · 相册");
  assert.equal(map.get("task:2"), "发布 · 无项目");
  assert.equal(hiddenCaptions([], []).get("task:1"), undefined);
});
