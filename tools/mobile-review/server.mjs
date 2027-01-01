import { startCore } from "./core.mjs";
import { createServer } from "node:http";
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { extname, join } from "node:path";

const [, , dist, version] = process.argv;
const port = Number(process.argv[5] || 19439);
const core = await startCore(process.argv[4]);
const host = "127.0.0.1";
const origin = `http://${host}:${port}`;
const folder = join(homedir(), "Library/Application Support/MemophinReview");
mkdirSync(folder, { recursive: true, mode: 0o700 });
const file = port === 19439 ? join(folder, "notes.json") : join(dist, "test-notes.json");
const types = { ".js": "text/javascript", ".png": "image/png", ".css": "text/css", ".ico": "image/x-icon", ".svg": "image/svg+xml" };
const read = () => existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : { next: 1, notes: [] };

const server = createServer(async (req, res) => {
  const send = (status, body = "", type = "text/plain") => {
    res.writeHead(status, { "Content-Type": type, "Cache-Control": "no-store",
      "X-Content-Type-Options": "nosniff", "Permissions-Policy": "microphone=(), camera=(), geolocation=()",
      "Content-Security-Policy": `default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; frame-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'; connect-src ${req.url === "/" || req.url === "/mobile/" ? "'self'" : "'none'"}` });
    res.end(body);
  };
  if (req.headers.host !== origin.slice(7) || (req.headers.origin && req.headers.origin !== origin)) return send(403);
  try {
    const path = req.url;
    if (path === "/core" && req.method === "POST") {
      if (req.headers.origin !== origin || req.headers["x-review"] !== "1") return send(403);
      let raw = "";
      req.setEncoding("utf8");
      for await (const chunk of req) {
        raw += chunk;
        if (raw.length > 262144) return send(413);
      }
      const { path: route, method, body } = JSON.parse(raw);
      const result = await core.request(route, method, body);
      return send(result.status, result.body, "application/json");
    }
    if (path === "/bridge.js") {
      const js = readFileSync(new URL("./bridge.js", import.meta.url), "utf8");
      return send(200, js.replace('"INSTANCE"', JSON.stringify(core.instance)), types[".js"]);
    }
    if (path === "/notes") {
      if (req.headers["x-review"] !== "1") return send(403);
      let data;
      if (req.method === "POST") {
        if (req.headers.origin !== origin || req.headers["content-type"] !== "application/json") return send(403);
        let raw = "";
        req.setEncoding("utf8");
        for await (const chunk of req) {
          raw += chunk;
          if (raw.length > 65536) return send(413);
        }
        const { id, text, anchor, remove, version: clientVersion } = JSON.parse(raw);
        if (!/^[a-f0-9]{40}$/.test(clientVersion)) return send(409);
        data = read();
        const old = data.notes.find(n => n.id === id);
        if (id != null && !old) return send(409);
        if (remove && old) data.notes.splice(data.notes.indexOf(old), 1);
        else {
          if (typeof text !== "string" || !text.trim() || text.length > 4000) return send(400);
          const updated = new Date().toISOString();
          if (old) Object.assign(old, { text, updated });
          else {
            if (!anchor?.page || typeof anchor.selector !== "string") return send(400);
            data.notes.push({ id: data.next++, version: anchor.version || clientVersion, anchor, text, created: updated, updated });
          }
        }
        writeFileSync(file + ".tmp", JSON.stringify(data, null, 2) + "\n", { mode: 0o600 });
        renameSync(file + ".tmp", file);
      } else if (req.method === "GET") data = read();
      else return send(405);
      return send(200, JSON.stringify({ version, notes: data.notes }), "application/json");
    }
    if (req.method !== "GET") return send(405);
    if (path === "/mobile/") {
      const html = readFileSync(join(dist, "index.html"), "utf8");
      return send(200, html.replace("<head>", '<head><script src="/bridge.js"></script>'), "text/html; charset=utf-8");
    }
    if (["/", "/review.js"].includes(path))
      return send(200, readFileSync(new URL("." + (path === "/" ? "/index.html" : path), import.meta.url)),
        types[extname(path)] || "text/html; charset=utf-8");
    if (/^\/mobile\/(assets\/)?[\w.-]+$/.test(path) && types[extname(path)])
      return send(200, readFileSync(join(dist, path.slice(8))), types[extname(path)]);
    send(404);
  } catch (err) {
    if (err.code === "ENOENT") return send(404);
    console.error("Review request failed");
    send(500);
  }
});
function listen() {
  server.listen(port, host);
}
server.on("listening", () => console.log(origin, version, file));
let attempts = 0;
server.on("error", err => {
  if (err.code !== "EADDRINUSE" || attempts++ > 3000) throw err;
  setTimeout(listen, 15);
});
listen();
