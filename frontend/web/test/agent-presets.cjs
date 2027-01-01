// Disposable loopback hub from conversations.cjs. Never log credentials.
const assert = require("node:assert/strict");

module.exports = async function presets(base, owner) {
  const call = async (token, path, body = {}, status = 200, method = "POST") => {
    const response = await fetch(base + "/api/" + path, {
      method,
      headers: {
        Authorization: "Bearer " + token,
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(body),
    });
    assert.equal(response.status, status, path + " " + response.status + " expected " + status);
    return response.json();
  };
  const tool = (key, op, args, status) => call(key, "skill/tools/" + op, args, status);
  const issue = (name, options, issuer = owner, status) =>
    call(issuer, "admin/tokens", { name, scopes: [], ...options }, status);
  for (const id of ["first", "second"])
    await call(owner, "projects", { id, display_name: id });
  const old = (await issue("legacy", {
    scopes: ["memory:read", "memory:cross_source", "project:first"],
  })).token;
  const unrestricted = (await issue("sources", { scopes: ["memory:read", "memory:cross_source"] })).token;
  await tool(unrestricted, "get_handoff", { project_id: "first" }, 403);
  await issue("denied", { agent_usage: "both" }, old, 403);
  await issue("mixed", { agent_usage: "read", sources: [] }, owner, 400);
  await issue("forged", { scopes: ["agent:shared", "memory:read"] }, owner, 400);
  const keys = {};
  for (const agent_usage of ["both", "upload", "read", "todos", "admin"]) {
    const grant = await issue("test-" + agent_usage, { agent_usage });
    assert.equal(grant.allowed_sources, null);
    keys[agent_usage] = grant.token;
  }
  await issue("admin-denied", { agent_usage: "both" }, keys.admin, 403);
  await call(owner, "projects", { id: "future", display_name: "future" });
  for (const [role, key] of Object.entries(keys)) {
    const permissions = await tool(key, "get_my_permissions");
    const admin = role === "admin";
    const read = ["read", "both", "admin"].includes(role);
    const write = ["upload", "both"].includes(role);
    const todos = ["both", "todos"].includes(role);
    assert.equal(permissions.allowed_tools.includes("report"), write);
    assert.equal(permissions.allowed_tools.includes("update_todo"), todos);
    assert.equal(permissions.allowed_tools.includes("get_transcripts"), false);
    assert.equal(permissions.allowed_tools.includes("merge_projects"), false);
    assert.equal(permissions.non_project_visibility, read ? "cross_source" : "none");
    assert.equal(!!permissions.reporting_guidance, write);
    for (const project_id of ["first", "second", undefined, "future"]) {
      const scope = { project_id };
      const allowed = !project_id || (!admin && project_id !== "future");
      const turn = { user: "private-" + project_id, reply: "reply" };
      const receipt = await tool(key, "report", { ...scope, turn, message_id: role + project_id }, allowed && write ? 200 : 403);
      if (role === "upload") assert(!JSON.stringify(receipt).includes("private-"));
      const handoff = await tool(key, "get_handoff", scope, allowed && read ? 200 : 403);
      if (allowed && read) assert(JSON.stringify(handoff).includes(turn.user), role + " " + project_id);
      const tasks = await tool(key, "list_todos", scope, allowed && role !== "upload" ? 200 : 403);
      const title = "shared-" + project_id;
      if (allowed && role !== "upload" && role !== "both") {
        const task = tasks.items.find(t => t.title === title);
        assert(task, role + " " + title);
        assert(!task.material_id);
        await tool(key, "update_todo", { ...scope, id: task.id, version: task.version, status: "done", message_id: role + title }, todos ? 200 : 403);
      }
      await tool(key, "create_todo", { ...scope, title, message_id: "create-" + role + title }, allowed && (write || todos) ? 200 : 403);
    }
  }
  const reader = await tool(keys.read, "get_my_permissions");
  const id = reader.source.split(":")[1];
  await call(owner, "admin/tokens/" + id, { allowed_sources: [] }, 200, "PATCH");
  assert.equal((await tool(keys.read, "get_my_permissions")).non_project_visibility, "none");
  for (const project_id of ["first", undefined]) {
    const result = await tool(keys.read, "get_handoff", { project_id });
    assert(!JSON.stringify(result).includes("private-"));
    assert.deepEqual((await tool(keys.read, "list_todos", { project_id })).items, []);
  }
  assert.equal((await tool(old, "get_my_permissions")).non_project_visibility, "own_only");
  assert(!JSON.stringify(await tool(old, "get_handoff")).includes("private-undefined"));
  console.log("Five Agent presets, issuer boundaries, legacy and future project isolation passed.");
};
