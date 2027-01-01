import test from "node:test";
import assert from "node:assert/strict";
import {
  ApiError,
  MemophinClient,
  MemoryCredentialStore,
} from "../src/index.ts";

function makeClient(handler) {
  const calls = [];
  const credentials = new MemoryCredentialStore();
  credentials.set("local", "tok-test-123");
  const client = new MemophinClient({
    target: {
      id: "local",
      credentialRef: "local",
      mode: "remote",
      runtime: "rust",
      baseUrl: "http://127.0.0.1:8765",
      label: "Local",
      status: "connected",
      instanceId: "inst-1",
    },
    credentialStore: credentials,
    requestAdapter: {
      async request(input) {
        calls.push(input);
        return handler(input);
      },
    },
  });
  return { client, calls };
}

test("fetchRecordingAudio sends auth & range headers and handles 200/206/403", async () => {
  const bytes = new Uint8Array([82, 73, 70, 70, 1, 2, 3, 4]);
  const { client, calls } = makeClient((input) => {
    if (input.headers?.Range === "bytes=0-3") {
      return {
        status: 206,
        ok: true,
        headers: new Headers({
          "content-type": "audio/wav",
          "content-range": "bytes 0-3/8",
          "accept-ranges": "bytes",
        }),
        blob: async () => new Blob([bytes.slice(0, 4)], { type: "audio/wav" }),
        text: async () => "",
        json: async () => ({}),
      };
    }
    return {
      status: 200,
      ok: true,
      headers: new Headers({
        "content-type": "audio/wav",
        "accept-ranges": "bytes",
      }),
      blob: async () => new Blob([bytes], { type: "audio/wav" }),
      text: async () => "",
      json: async () => ({}),
    };
  });

  assert.equal(
    client.getRecordingAudioUrl(42),
    "http://127.0.0.1:8765/api/recordings/42/audio",
  );

  const full = await client.fetchRecordingAudio(42);
  assert.equal(full.status, 200);
  assert.equal(full.contentType, "audio/wav");
  assert.equal(full.acceptRanges, "bytes");
  assert.equal(full.data.byteLength, 8);
  assert.equal(calls[0].headers.Authorization, "Bearer tok-test-123");

  const partial = await client.fetchRecordingAudio(42, { range: "bytes=0-3" });
  assert.equal(partial.status, 206);
  assert.equal(partial.contentRange, "bytes 0-3/8");
  assert.equal(partial.data.byteLength, 4);

  const denied = makeClient(() => ({
    status: 403,
    ok: false,
    headers: new Headers({ "content-type": "application/json" }),
    text: async () => JSON.stringify({ code: "permission_denied", error: "denied" }),
    json: async () => ({ code: "permission_denied", error: "denied" }),
  }));
  await assert.rejects(
    () => denied.client.fetchRecordingAudio(42),
    (err) => err instanceof ApiError && err.status === 403 && err.code === "permission_denied",
  );
});

test("deleteRecording sends DELETE with X-Memophin-Admin header", async () => {
  const { client, calls } = makeClient(() => ({
    status: 200,
    ok: true,
    headers: new Headers({ "content-type": "application/json" }),
    text: async () =>
      JSON.stringify({
        ok: true,
        id: 7,
        source: "phone",
        deleted_segments: 2,
        audio_file_deleted: true,
        audio_file_missing: false,
      }),
    json: async () => ({
      ok: true,
      id: 7,
      source: "phone",
      deleted_segments: 2,
      audio_file_deleted: true,
      audio_file_missing: false,
    }),
  }));

  const res = await client.deleteRecording(7);
  assert.equal(res.ok, true);
  assert.equal(res.deleted_segments, 2);
  assert.equal(calls[0].method, "DELETE");
  assert.match(calls[0].path, /\/api\/recordings\/7$/);
  assert.equal(calls[0].headers["X-MemoBaton-Admin"], "1");
});

test("downloadResource posts to /api/admin/resources/download", async () => {
  const { client, calls } = makeClient(() => ({
    status: 200,
    ok: true,
    headers: new Headers({ "content-type": "application/json" }),
    text: async () =>
      JSON.stringify({
        ok: true,
        id: "dict.demo",
        version: "2.0.0",
        resumed_from_bytes: 512,
        fallback_reset: false,
      }),
    json: async () => ({
      ok: true,
      id: "dict.demo",
      version: "2.0.0",
      resumed_from_bytes: 512,
      fallback_reset: false,
    }),
  }));

  const res = await client.downloadResource({
    manifest: { id: "dict.demo", version: "2.0.0", sha256: "a".repeat(64) },
    url: "https://models.example.com/dict.bin",
  });
  assert.equal(res.ok, true);
  assert.equal(res.resumed_from_bytes, 512);
  assert.equal(calls[0].method, "POST");
  assert.match(calls[0].path, /\/api\/admin\/resources\/download$/);
  assert.equal(calls[0].headers["X-MemoBaton-Admin"], "1");
});
