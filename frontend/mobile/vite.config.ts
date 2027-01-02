import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

const pkgVersion: string = JSON.parse(
  readFileSync(resolve(__dirname, "package.json"), "utf8"),
).version;
const releaseVersion = process.env.MEMOBATON_RELEASE_VERSION?.trim() || pkgVersion;
const mobileBuild = process.env.MEMOBATON_MOBILE_BUILD?.trim() || "";

function writeMobileMetaPlugin(): Plugin {
  let outDir = resolve(__dirname, "dist");
  return {
    name: "memobaton-mobile-meta",
    configResolved(cfg) {
      outDir = resolve(cfg.root, cfg.build.outDir);
    },
    closeBundle() {
      mkdirSync(outDir, { recursive: true });
      writeFileSync(
        resolve(outDir, "web-meta.json"),
        JSON.stringify(
          {
            component: "mobile",
            release_version: releaseVersion,
            build: mobileBuild || "dev",
          },
          null,
          2,
        ) + "\n",
        "utf8",
      );
    },
  };
}

const port = process.env.MEMOBATON_MOBILE_API_PORT;
if (port && (!/^[1-9]\d{0,4}$/.test(port) || +port > 65535 || ["8765", "8766"].includes(port)))
  throw Error("Invalid isolated API port");
const local = {
  host: "127.0.0.1",
  port: 19433,
  strictPort: true,
  cors: false,
  proxy: port ? { "/api/": { target: "http://127.0.0.1:" + port, changeOrigin: false } } : {},
};
export default defineConfig({
  base: "./",
  plugins: [react(), tailwindcss(), writeMobileMetaPlugin()],
  resolve: {
    dedupe: ["react", "react-dom", "lucide-react"],
    alias: {
      "@memobaton/shared": resolve(__dirname, "../shared/src/index.ts"),
      "@memophin/shared": resolve(__dirname, "../shared/src/index.ts"),
    },
  },
  define: {
    __APP_RELEASE_VERSION__: JSON.stringify(releaseVersion),
    __WEB_BUILD__: JSON.stringify(mobileBuild || "dev"),
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (
            id.includes("node_modules/react/") ||
            id.includes("node_modules/react-dom/") ||
            id.includes("node_modules/scheduler/")
          ) {
            return "vendor-react";
          }
          if (id.includes("node_modules/lucide-react")) {
            return "vendor-icons";
          }
        },
      },
    },
  },
  preview: local,
  server: {
    ...local,
    fs: {
      allow: [__dirname, resolve(__dirname, "../shared/src"), resolve(__dirname, "../shared/ui")],
    },
  },
});
