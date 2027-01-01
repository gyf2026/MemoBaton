// Run after npm run build. No server, stored credentials or external requests.
const { chromium } = require("playwright-core");
const assert = require("node:assert/strict");
const path = require("node:path");

async function check(browser) {
  const page = await browser.newPage({ locale: "zh-CN", serviceWorkers: "block" });
  page.setDefaultTimeout(5000);
  const origin = "https://basic.invalid";
  const calls = [];
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  await page.route("**/*", async route => {
    const url = new URL(route.request().url());
    if (url.origin !== origin) return route.abort();
    const key = url.pathname;
    if (!key.startsWith("/api/")) {
      return route.fulfill({ path: path.resolve(__dirname, "../dist", key === "/" ? "index.html" : key.slice(1)) });
    }
    calls.push(key);
    const data = {
      "/api/instance": { instance_id: "basic" },
      "/api/core/status": { instance_id: "basic" },
      "/api/context/get_my_permissions": {
        source: "agent:1", scopes: ["memory:read", "transcript:write"],
        allowed_tools: ["list_agent_conversations", "list_project_history"],
      },
      "/api/projects": { items: [] },
      "/api/context/list_agent_conversations": { items: [], has_more: false },
      "/api/context/list_project_history": { items: [], has_more: false },
      // The timeline is readable without granting access to raw transcripts.
      "/api/memories": url.searchParams.get("kind") === "timeline" && { items: [] },
    }[key];
    if (data) return route.fulfill({ json: data });
    errors.push(key + url.search);
    return route.fulfill({ status: 403, json: { code: "permission_denied" } });
  });
  await page.goto(origin);
  await page.locator("[name=token]").fill("fixture");
  await page.locator("[name=token]").press("Enter");
  await page.locator(".home .activityFeed").waitFor();
  assert.deepEqual(await page.locator("#sort [data-a]").evaluateAll(nodes => nodes.map(n => n.dataset.a)),
    ["today", "library", "time"]);
  for (const key of ["library", "time", "today"]) {
    await page.locator('#sort [data-a="' + key + '"]').click();
    await page.locator('.A[data-page="' + key + '"]').waitFor();
  }
  for (const key of ["tasks", "audio", "watch", "people"]) {
    await page.evaluate(key => new Promise(resolve => {
      window.addEventListener("hashchange", () => requestAnimationFrame(() => resolve()), { once: true });
      location.hash = key;
    }), key);
    await page.locator(".home .activityFeed").waitFor();
  }
  await page.waitForLoadState("networkidle");
  assert.deepEqual(errors, []);
  assert.ok(calls.includes("/api/memories"));
  assert.ok(calls.includes("/api/context/list_agent_conversations"));
  assert.equal(calls.filter(key => key === "/api/context/get_my_permissions").length, 1);
}
(async () => {
  const browser = await chromium.launch({ channel: "chrome", args: ["--disable-background-networking"] });
  try { await check(browser); }
  finally { await browser.close(); }
})();
