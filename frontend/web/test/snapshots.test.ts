import test from "node:test";
import assert from "node:assert/strict";
import { accessKey } from "../../shared/src/sessions.ts";
import { Snapshots } from "../../shared/ui/snapshots.ts";

const tick = () => new Promise<void>((resolve) => queueMicrotask(resolve));
const notify = () => {};
function deferred() {
  let resolve!: (s: string) => void;
  const promise = new Promise<string>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

test("one flight, synchronous return and foreground recheck at exactly ten seconds", async () => {
  let time = 0,
    calls = 0;
  const store = new Snapshots(() => time);
  const read = () =>
    store.subscribe(
      "todos",
      () => {},
      async () => ++calls,
    );
  const a = read(),
    b = read();
  a();
  await tick();
  b();
  time = 9999;
  read()();
  assert.equal(calls, 1);
  time = 10000;
  const detach = read();
  assert.equal(store.get("todos").data, 1);
  await tick();
  assert.equal(store.get("todos").data, 2);
  time += 20000;
  store.resume(); // ordinary periodic permission check
  assert.equal(calls, 2);
  store.pause();
  store.read("todos", true);
  assert.equal(calls, 2);
  store.resume();
  await tick();
  assert.equal(calls, 3);
  detach();
});

test("different centers, grants and filters never consume retired or late results", async () => {
  const retired = new Snapshots(),
    other = new Snapshots();
  const old = deferred();
  retired.subscribe("all", notify, () => old.promise);
  other.subscribe("all", notify, async () => "other");
  other.subscribe("project", notify, async () => "filtered");
  retired.close();
  old.resolve("private");
  await tick();
  assert.equal(retired.get("all").data, undefined);
  assert.equal(other.get("all").data, "other");
  assert.equal(other.get("project").data, "filtered");
  other.pause();
  other.invalidate(true);
  assert.equal(other.get("all").data, undefined);
  assert.equal(other.get("project").data, undefined);
});

test("writes fence old results and reload bypasses freshness", async () => {
  const store = new Snapshots();
  const slow = deferred();
  let calls = 0;
  store.subscribe("tasks", notify, () => (++calls === 1 ? slow.promise : Promise.resolve("new" + calls)));
  store.invalidate();
  slow.resolve("stale");
  await tick();
  assert.equal(store.get("tasks").data, "new2");
  store.read("tasks", true);
  await tick();
  assert.equal(store.get("tasks").data, "new3");
});

test("denial does not loop, failed reads clear rows and reconnect retries", async () => {
  const store = new Snapshots();
  let calls = 0;
  store.subscribe("voice", notify, async () => {
    if (++calls === 2) throw Error("offline");
    return calls;
  });
  await tick();
  store.hold(true);
  store.hold(false);
  assert.equal(calls, 1);
  store.read("voice", true);
  await tick();
  assert.equal(store.get("voice").data, undefined);
  store.resume(true);
  await tick();
  assert.equal(store.get("voice").data, 3);
});

test("writes hide inactive rows, but the revalidator can rebuild the loaded prefix", async () => {
  const store = new Snapshots();
  const detach = store.subscribe("page", notify, async () => ({ depth: 2, rows: ["deleted"] }));
  await tick();
  detach();
  store.invalidate();
  assert.equal(store.get("page").data, undefined);
  store.subscribe<{ depth: number; rows: string[] }>("page", notify, async (_, before) => ({
    depth: before?.depth ?? 1,
    rows: ["edited"],
  }));
  await tick();
  assert.deepEqual(store.get("page").data, { depth: 2, rows: ["edited"] });
});

test("offline probe drops dormant snapshots and waits for verified recovery", async () => {
  const store = new Snapshots();
  let count = 0;
  const read = () => store.subscribe("todos", notify, async () => ++count);
  const detach = read();
  await tick();
  detach();
  store.offline();
  read();
  assert.equal(store.get("todos").data, undefined);
  assert.equal(count, 1);
  store.resume(true);
  await tick();
  assert.equal(store.get("todos").data, 2);
});

test("the same identity can lose access while the permission probe still succeeds", () => {
  const grant = {
    source: "agent:3",
    scopes: ["memory:read", "commitments:read"],
    allowed_sources: ["agent:1", "agent:2"],
    non_project_visibility: "allowed_sources",
  };
  const key = accessKey(grant);
  assert.equal(key, accessKey({ ...grant, allowed_sources: [...grant.allowed_sources].reverse() }));
  assert.notEqual(key, accessKey({ ...grant, allowed_sources: ["agent:2"] }));
  assert.notEqual(key, accessKey({ ...grant, scopes: ["memory:read"] }));
  assert.notEqual(key, accessKey({ ...grant, non_project_visibility: "none" }));
});

test("foreground and background first pages share one flight in either order", async () => {
  for (const foregroundFirst of [true, false]) {
    const store = new Snapshots();
    const page = deferred();
    let calls = 0;
    const load = () => { calls++; return page.promise; };
    if (!foregroundFirst) store.prefetch("page", load);
    const detach = store.subscribe("page", notify, load);
    if (foregroundFirst) store.prefetch("page", load);
    detach();
    page.resolve("first");
    await tick();
    assert.equal(store.get("page").data, "first");
    store.subscribe("page", notify, load)();
    store.invalidate();
    assert.equal(calls, 1);
    assert.equal(store.get("page").data, undefined);
  }
});

test("prefetch respects pause, retirement, failed reads and independent centers", async () => {
  const a = new Snapshots(), b = new Snapshots();
  const old = deferred();
  let calls = 0;
  a.pause();
  a.prefetch("list", () => { calls++; return old.promise; });
  assert.equal(calls, 0);
  a.resume();
  assert.equal(calls, 1);
  a.close();
  b.prefetch("list", async () => { throw Error("offline"); });
  await tick();
  b.subscribe("list", notify, async () => "B");
  old.resolve("A");
  await tick();
  assert.equal(a.get("list").data, undefined);
  assert.equal(b.get("list").data, "B");
});

test("bootstrap metadata keeps its original timestamp and cannot replace later results", async () => {
  let now = 9999;
  const store = new Snapshots(() => now);
  store.seed("core", "connected", 0);
  let calls = 0;
  store.subscribe("core", notify, async () => ++calls);
  assert.equal(calls, 0);
  now++;
  store.read("core");
  await tick();
  store.seed("core", "late", now);
  assert.equal(store.get("core").data, 1);
});
