import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, copyFileSync, chmodSync } from "node:fs";
import { homedir } from "node:os";
import { setTimeout as wait } from "node:timers/promises";
import { createServer } from "node:net";

export async function startCore(binary) {
  const dir = mkdtempSync("/private/tmp/memophin-review-");
  const exe = dir + "/server";
  copyFileSync(binary, exe);
  chmodSync(exe, 0o700);
  const profile = `(version 1)(allow default)(deny network-outbound)
    (deny file-read* (subpath "${homedir()}"))
    (deny file-write* (require-not (subpath "${dir}")))
    (deny process-exec (require-not (literal "${exe}")))`;
  const args = ["-p", profile, exe, "--data-dir", dir + "/data"];
  const options = { cwd: dir, env: { HOME: dir, TMPDIR: dir, PATH: "/usr/bin:/bin",
    MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD: "1" } };
  const createToken = (name, scope) => execFileSync("/usr/bin/sandbox-exec", [...args, "token", "create", "--name", name,
    "--scopes", scope, "--client", "mobile-review"], { ...options, stdio: ["ignore","pipe","ignore"] }).toString().trim();
  const token = createToken("preview", "owner");
  const promptToken = createToken("preview-prompt", "transcript:write");
  const socket = createServer();
  await new Promise(resolve => socket.listen(0, "127.0.0.1", resolve));
  const port = socket.address().port;
  await new Promise(resolve => socket.close(resolve));
  const child = spawn("/usr/bin/sandbox-exec", [...args, "--require-token", "--host", "127.0.0.1", "--port", String(port)],
    { ...options, stdio: "ignore" });
  process.on("exit", () => child.kill());
  for (const signal of ["SIGINT", "SIGTERM"]) process.once(signal, () => process.exit(0));
  child.on("exit", () => process.exit(1));
  const base = "http://127.0.0.1:" + port;
  for (let n = 0; n < 80; n++) {
    const instance = await fetch(base + "/api/instance", {redirect:"error"}).then(r => r.json()).catch(() => null);
    if (instance?.instance_id) {
      console.log("Isolated Core", dir, port);
      return { instance: instance.instance_id, async request(path, method, body) {
        const blocked = { status: 403, body: '{"code":"preview_disabled"}' };
        if (typeof path !== "string" || !path.startsWith("/api/") || typeof method !== "string") return blocked;
        const url = new URL(path, base);
        const safeRead = method === "GET" && /^\/api\/(instance|status|core\/status|recordings\/(status|voice-sample(\/profiles)?)|segments|admin\/[a-z0-9_/-]+|todos|memories|people|projects|timeline)$/.test(url.pathname);
        const safeWrite = /^(POST|PUT)$/.test(method) && /^\/api\/(context\/(get_my_permissions|list_[a-z_]+|get_transcripts)|core\/low_power|admin\/(hub-name|guided-settings|settings|rules|listening\/pause|agents\/policy|plugins\/(plan|(images|tts|semantic|insights|skill_api|mcp_http|transcription|voiceprint|capture_http|devices|mic)\/(enable|disable))|llm\/disable))$/.test(url.pathname);
        if (url.origin !== base || url.username || url.password || (!safeRead && !safeWrite))
          return blocked;
        if (safeWrite) {
          const payload = JSON.parse(body || "{}");
          if (/"(api_key|password|secret|token|base_url|cloud_consent)"\s*:/i.test(JSON.stringify(payload))) return blocked;
          if (url.pathname === "/api/admin/settings" && "semantic" in payload) return blocked;
          if (url.pathname === "/api/admin/guided-settings" && "voice_silence_secs" in payload) return blocked;
        }
        const prompt = method === "GET" && url.pathname === "/api/recordings/voice-sample";
        const r = await fetch(url, { method, redirect: "error",
          headers: { "X-MemoBaton-Admin": "1", Authorization: "Bearer " + (prompt ? promptToken : token), "Content-Type": "application/json" },
          body: method === "GET" ? undefined : body });
        const text = await r.text();
        if (text.includes(token) || text.includes(promptToken)) throw Error("Unexpected response");
        return { status: r.status, body: text };
      }};
    }
    await wait(100);
  }
  throw Error("Core startup failed");
}
