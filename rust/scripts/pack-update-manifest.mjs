#!/usr/bin/env node
/**
 * Generate (and optionally Ed25519-sign) `update-manifest.json` from release assets.
 *
 * Usage:
 *   node rust/scripts/pack-update-manifest.mjs \
 *     --dir dist-assets \
 *     --tag v1.0.0 \
 *     --version 1.0.0 \
 *     [--base-manifest existing-update-manifest.json] \
 *     [--web-build 1.0.0-abc12345] \
 *     [--mobile-build 1.0.0-abc12345] \
 *     [--android-version-code 10000] \
 *     [--pem /secure/update-ed25519.pem] \
 *     [--require-signature] \
 *     [--expected-public-key <64-hex>] \
 *     --out dist-assets/update-manifest.json
 */
import { createHash, createPrivateKey, createPublicKey, sign, verify } from "node:crypto";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (!k.startsWith("--")) continue;
    const key = k.slice(2);
    if (key === "require-signature") {
      out[key] = true;
    } else {
      out[key] = argv[i + 1];
      i++;
    }
  }
  return out;
}

function sha256File(path) {
  const h = createHash("sha256");
  h.update(readFileSync(path));
  return h.digest("hex");
}

function readJsonIfExists(path) {
  if (!existsSync(path)) return null;
  return JSON.parse(readFileSync(path, "utf8"));
}

const args = parseArgs(process.argv.slice(2));
const dir = args.dir;
const tag = args.tag;
const version = (args.version || tag || "").replace(/^v/, "");
const outPath = args.out || (dir ? join(dir, "update-manifest.json") : "");

if (!dir || !tag || !version || !outPath) {
  console.error("Usage: pack-update-manifest.mjs --dir <DIR> --tag <TAG> --version <VER> --out <FILE> [--base-manifest <FILE>] [--pem <PEM>] [--require-signature] [--expected-public-key <HEX>]");
  process.exit(2);
}

const pemSource = args.pem ? readFileSync(args.pem, "utf8") : process.env.MEMOBATON_UPDATE_SIGNING_KEY_PEM || "";
let signingKey = null;
let derivedPubKey = "";
const expectedPubKey = (args["expected-public-key"] || "").trim().toLowerCase();
if (pemSource.trim()) {
  signingKey = createPrivateKey(pemSource);
  if (signingKey.asymmetricKeyType !== "ed25519") {
    throw new Error("Expected an Ed25519 private key");
  }
  const { x } = createPublicKey(signingKey).export({ format: "jwk" });
  derivedPubKey = Buffer.from(x, "base64url").toString("hex").toLowerCase();
  if (expectedPubKey && derivedPubKey !== expectedPubKey) {
    throw new Error(`Derived public key (${derivedPubKey}) does not match --expected-public-key (${expectedPubKey})`);
  }
} else if (args["require-signature"]) {
  throw new Error("Missing Ed25519 signing key while --require-signature is set");
}

let targets = {};
if (args["base-manifest"]) {
  const baseEnv = readJsonIfExists(args["base-manifest"]);
  if (!baseEnv || typeof baseEnv.payload !== "string" || typeof baseEnv.sha256 !== "string") {
    throw new Error(`Invalid --base-manifest file: ${args["base-manifest"]}`);
  }
  const payloadBytes = Buffer.from(baseEnv.payload, "utf8");
  const actualBaseSha = createHash("sha256").update(payloadBytes).digest("hex");
  if (actualBaseSha !== baseEnv.sha256.trim().toLowerCase()) {
    throw new Error("Base manifest SHA-256 mismatch");
  }
  const verifyPubHex = expectedPubKey || derivedPubKey;
  if (verifyPubHex) {
    if (typeof baseEnv.signature !== "string" || !/^[0-9a-fA-F]{128}$/.test(baseEnv.signature.trim())) {
      throw new Error("Base manifest is missing a valid Ed25519 signature");
    }
    const pubObj = createPublicKey({
      key: { kty: "OKP", crv: "Ed25519", x: Buffer.from(verifyPubHex, "hex").toString("base64url") },
      format: "jwk",
    });
    if (!verify(null, payloadBytes, pubObj, Buffer.from(baseEnv.signature.trim(), "hex"))) {
      throw new Error("Base manifest Ed25519 signature verification failed");
    }
  }
  const baseManifest = JSON.parse(baseEnv.payload);
  if (baseManifest.schema !== 1 || !baseManifest.targets || typeof baseManifest.targets !== "object") {
    throw new Error("Base manifest has unsupported schema or missing targets");
  }
  targets = { ...baseManifest.targets };
}

const files = readdirSync(dir).sort();

function addTarget(key, file, extra = {}) {
  const full = join(dir, file);
  const st = statSync(full);
  targets[key] = {
    version,
    file,
    sha256: sha256File(full),
    size_bytes: st.size,
    requires_restart: true,
    ...extra,
  };
}

for (const file of files) {
  if (file.startsWith("delta-")) continue;

  let m;
  if ((m = file.match(/^memobaton-web-(.+)\.zip$/))) {
    const build = args["web-build"] || m[1];
    addTarget("web", file, { host_release: version, build, requires_restart: false });
  } else if ((m = file.match(/^memobaton-mobile-(.+)\.zip$/))) {
    const build = args["mobile-build"] || m[1];
    addTarget("mobile", file, { host_release: version, build, requires_restart: false });
  } else if (/^MemoBaton-macos-.+-arm64\.zip$/.test(file)) {
    addTarget("macos-arm64", file);
  } else if (/^MemoBaton-macos-.+-x64\.zip$/.test(file)) {
    addTarget("macos-x64", file);
  } else if (/^MemoBaton-windows-.+-x64\.zip$/.test(file)) {
    addTarget("windows-x64", file);
  } else if (/^memobaton-android-.+-signed\.apk$/.test(file)) {
    const vc = args["android-version-code"] ? Number(args["android-version-code"]) : NaN;
    if (!Number.isInteger(vc) || vc <= 0) {
      throw new Error(`Android release asset ${file} requires a positive integer --android-version-code`);
    }
    addTarget("android-arm64", file, { version_code: vc });
  } else if (/^memobaton-server-.+-linux-x86_64\.tar\.gz$/.test(file)) {
    addTarget("linux-x86_64", file);
  } else if (/^memobaton-server-.+-macos-arm64\.tar\.gz$/.test(file)) {
    addTarget("server-macos-arm64", file);
  } else if (/^memobaton-server-.+-macos-x64\.tar\.gz$/.test(file)) {
    addTarget("server-macos-x64", file);
  } else if (/^memobaton-server-.+-windows-x64\.zip$/.test(file)) {
    addTarget("server-windows-x64", file);
  }
}

// Attach optional delta artifacts (must start with `delta-`).
for (const file of files) {
  if (!file.startsWith("delta-") || file.endsWith(".json")) continue;
  const full = join(dir, file);
  const st = statSync(full);
  const meta = readJsonIfExists(join(dir, `${file}.delta-meta.json`));
  if (/^delta-MemoBaton-windows-.+-x64\.zip$/.test(file) && targets["windows-x64"]) {
    const kind = meta?.kind || "runtime-reuse";
    const delta = {
      file,
      sha256: sha256File(full),
      size_bytes: st.size,
      kind,
    };
    if (kind === "runtime-reuse") {
      if (!meta?.runtime_hashes || typeof meta.runtime_hashes !== "object" || !Object.keys(meta.runtime_hashes).length) {
        throw new Error(`Delta ${file} is missing runtime_hashes in ${file}.delta-meta.json`);
      }
      delta.runtime_hashes = meta.runtime_hashes;
    } else if (meta?.from_version) {
      delta.from_version = meta.from_version;
      if (meta.from_sha256) delta.from_sha256 = meta.from_sha256;
    }
    targets["windows-x64"].delta = delta;
  }
}

const manifest = {
  schema: 1,
  release_version: version,
  tag,
  published_at: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
  targets,
};

const payload = JSON.stringify(manifest);
const envelope = {
  payload,
  sha256: createHash("sha256").update(payload).digest("hex"),
};

if (signingKey) {
  envelope.signature = sign(null, Buffer.from(payload), signingKey).toString("hex");
  console.error("MEMOBATON_UPDATE_PUBLIC_KEY=" + derivedPubKey);
} else {
  console.error("Warning: No Ed25519 signing key provided; update-manifest.json is unsigned.");
}

const serialized = JSON.stringify(envelope, null, 2) + "\n";
if (Buffer.byteLength(serialized) > 256_000) {
  throw new Error("Update manifest exceeds 256 KB limit");
}
writeFileSync(outPath, serialized, "utf8");
console.log(`Wrote ${outPath} with ${Object.keys(targets).length} targets`);
