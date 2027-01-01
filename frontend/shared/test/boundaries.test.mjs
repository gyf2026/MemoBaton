import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, relative, resolve, sep } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const frontend = fileURLToPath(new URL("../../", import.meta.url));

test("each app imports only its own source and shared code, including lazy views and CSS", () => {
  for (const dir of ["web/src", "mobile/src", "shared/src", "shared/ui"]) {
    const root = resolve(frontend, dir);
    const owner = dir.split("/")[0];
    for (const name of readdirSync(root, { recursive: true })) {
      if (!/\.(?:tsx?|css)$/.test(name)) continue;
      const file = resolve(root, name);
      const source = readFileSync(file, "utf8");
      // Include re-exports, side effects, dynamic imports, glob prefixes and CSS @imports.
      const imports = /(?:\bfrom|\bimport(?:\.meta\.glob)?|url)\s*\(?\s*["'`](\.{1,2}\/[^"'`]+)["'`]/g;
      for (const [, specifier] of source.matchAll(imports)) {
        const target = relative(frontend, resolve(dirname(file), specifier)).split(sep)[0];
        assert.ok(target === owner || target === "shared", dir + "/" + name + " imports " + specifier);
      }
    }
  }
});
