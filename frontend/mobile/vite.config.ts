import { resolve } from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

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
  plugins: [react(), tailwindcss()],
  resolve: {
    dedupe: ["react", "react-dom", "lucide-react"],
    alias: {
      "@memobaton/shared": resolve(__dirname, "../shared/src/index.ts"),
      "@memophin/shared": resolve(__dirname, "../shared/src/index.ts"),
    },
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
