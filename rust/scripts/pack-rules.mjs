// node scripts/pack-rules.mjs memory_rules.json [private-ed25519.pem] > rules.json
import { readFileSync } from "node:fs";
import { createHash, createPrivateKey, createPublicKey, sign } from "node:crypto";
const [, , input, pem] = process.argv;
const payload = readFileSync(input, "utf8");
JSON.parse(payload);
const envelope = { payload, sha256: createHash("sha256").update(payload).digest("hex") };
if (pem) {
  const key = createPrivateKey(readFileSync(pem));
  if (key.asymmetricKeyType !== "ed25519") throw Error("Expected an Ed25519 key");
  envelope.signature = sign(null, Buffer.from(payload), key).toString("hex");
  const { x } = createPublicKey(key).export({ format: "jwk" });
  console.error("MEMOBATON_RULES_PUBLIC_KEY=" + Buffer.from(x, "base64url").toString("hex"));
}
const json = JSON.stringify(envelope);
if (Buffer.byteLength(json) >= 256000) throw Error("Package too large");
console.log(json);
