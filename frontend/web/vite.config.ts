import { defineConfig, type Plugin } from "vite";
import react from "@vitejs/plugin-react";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const pkgVersion: string = JSON.parse(
  readFileSync(resolve(__dirname, "package.json"), "utf8"),
).version;
const releaseVersion = process.env.MEMOBATON_RELEASE_VERSION?.trim() || pkgVersion;
const webBuild = process.env.MEMOBATON_WEB_BUILD?.trim() || "";

function writeWebMetaPlugin(): Plugin {
  let outDir = resolve(__dirname, "dist");
  return {
    name: "memobaton-web-meta",
    configResolved(cfg) {
      outDir = resolve(cfg.root, cfg.build.outDir);
    },
    closeBundle() {
      mkdirSync(outDir, { recursive: true });
      writeFileSync(
        resolve(outDir, "web-meta.json"),
        JSON.stringify(
          {
            component: "web",
            release_version: releaseVersion,
            build: webBuild || "dev",
          },
          null,
          2,
        ) + "\n",
        "utf8",
      );
    },
  };
}

// Development only. No default backend or proxy to the legacy service.
const ports = (process.env.MEMOBATON_WEB_PORTS || process.env.MEMOPHIN_WEB_PORTS || "")
  .split(",")
  .filter(Boolean);
const proxy: Record<string, { target: string; rewrite: (path: string) => string }> = {};
for (const port of ports) {
  if (!/^[1-9]\d{0,4}$/.test(port) || +port > 65535 || port === "8765")
    throw Error("Invalid isolated Rust port");
  const prefix = "/rust-" + port;
  proxy["^" + prefix + "/api/"] = {
    target: "http://127.0.0.1:" + port,
    rewrite: (path) => path.slice(prefix.length),
  };
}
const local = { host: "127.0.0.1", strictPort: true, proxy, cors: false };
export default defineConfig(({ command }) => ({
  plugins: [react(), writeWebMetaPlugin()],
  resolve: {
    dedupe: ["react", "react-dom", "lucide-react"],
    alias: { "@memobaton/shared": resolve(__dirname, "../shared/src/index.ts") },
  },
  define: {
    __WEB_VERSION__: JSON.stringify(releaseVersion),
    __APP_RELEASE_VERSION__: JSON.stringify(releaseVersion),
    __WEB_BUILD__: JSON.stringify(webBuild || "dev"),
    __PORTS__: JSON.stringify(command === "serve" ? ports : []),
  },
  server: {
    ...local,
    port: 19431,
    fs: {
      allow: [__dirname, resolve(__dirname, "../shared/src"), resolve(__dirname, "../shared/ui")],
    },
  },
  preview: { ...local, port: 19432 },
}));
