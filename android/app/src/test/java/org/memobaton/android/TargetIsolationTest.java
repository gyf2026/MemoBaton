package org.memobaton.android;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

public final class TargetIsolationTest {
    @Rule
    public TemporaryFolder tmp = new TemporaryFolder();

    @Test
    public void isolatesPythonAndRustLocalQueuesIncludingLegacyMetadata() {
        String url = "http://127.0.0.1:8766";

        // Unbound legacy clips stay on disk, never auto-upload.
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "", "",
                "local", url, "python", ""
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "", "",
                "local", url, "rust", ""
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "", "",
                "local", url, "rust", "inst-rust-1"
        ));

        // Even matching instance IDs cannot revive an obsolete runtime or retarget its clips.
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "python", "same",
                "local", url, "python", "same"
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "python", "same",
                "local", url, "rust", "same"
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "python", "",
                "local", url, "python", ""
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "python", "",
                "local", url, "rust", "inst-rust-1"
        ));

        // Explicit rust clip never drains into python or another rust instance.
        assertTrue(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "rust", "inst-rust-1",
                "local", url, "rust", "inst-rust-1"
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "rust", "inst-rust-1",
                "local", url, "rust", "inst-rust-2"
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "rust", "inst-rust-1",
                "local", url, "rust", ""
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", url, "rust", "inst-rust-1",
                "local", url, "python", ""
        ));
    }

    @Test
    public void isolatesRemoteTargetsByUrlAndInstanceId() {
        String urlA = "https://alpha.example.com";
        String urlB = "https://beta.example.com";

        assertTrue(ContinuousRecorder.matchesQueuedTarget(
                "remote", urlA + "/", "remote", "uuid-a",
                "remote", urlA, "remote", "uuid-a"
        ));
        // Same URL, different server instance_id (e.g., server reinstalled).
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "remote", urlA, "remote", "uuid-a",
                "remote", urlA, "remote", "uuid-b"
        ));
        // One side has instance_id, the other does not.
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "remote", urlA, "remote", "",
                "remote", urlA, "remote", "uuid-a"
        ));
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "remote", urlA, "remote", "uuid-a",
                "remote", urlA, "remote", ""
        ));
        // Different URL.
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "remote", urlA, "remote", "uuid-a",
                "remote", urlB, "remote", "uuid-a"
        ));
        // Cross-mode blocked even with same URL.
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "local", "http://127.0.0.1:8766", "rust", "uuid-a",
                "remote", "http://127.0.0.1:8766", "remote", "uuid-a"
        ));
        // Missing target_mode rejected.
        assertFalse(ContinuousRecorder.matchesQueuedTarget(
                "", urlA, "remote", "uuid-a",
                "remote", urlA, "remote", "uuid-a"
        ));
    }

    @Test
    public void drainsOnlyMatchingClipsFromDiskQueue() throws Exception {
        File dir = tmp.getRoot();
        byte[] audio = {0, 1, 2, 3};

        // 1. Legacy local clip without target_runtime
        RecordingQueue.persist(dir, "100-legacypy", audio,
                "{\"id\":\"legacypy\",\"target_mode\":\"local\",\"target_url\":\"http://127.0.0.1:8766\"}");
        // 2. Explicit Python local clip
        RecordingQueue.persist(dir, "200-py", audio,
                "{\"id\":\"py\",\"target_mode\":\"local\",\"target_url\":\"http://127.0.0.1:8766\",\"target_runtime\":\"python\",\"target_instance_id\":\"\"}");
        // 3. Rust local clip instance 1
        RecordingQueue.persist(dir, "300-rust1", audio,
                "{\"id\":\"rust1\",\"recording_flush\":true,\"credential_id\":\"key1\",\"target_id\":\"local-rust\",\"target_mode\":\"local\",\"target_url\":\"http://127.0.0.1:8766\",\"target_runtime\":\"rust\",\"target_instance_id\":\"inst-1\"}");
        // 4. Rust local clip instance 2
        RecordingQueue.persist(dir, "400-rust2", audio,
                "{\"id\":\"rust2\",\"target_mode\":\"local\",\"target_url\":\"http://127.0.0.1:8766\",\"target_runtime\":\"rust\",\"target_instance_id\":\"inst-2\"}");
        // 5. Remote clip
        RecordingQueue.persist(dir, "500-rem1", audio,
                "{\"id\":\"rem1\",\"target_mode\":\"remote\",\"target_url\":\"https://r.example.com\",\"target_runtime\":\"remote\",\"target_instance_id\":\"rem-inst-1\"}");
        // 6. Unbound .pcm without .json
        Files.write(new File(dir, "600-unbound.pcm").toPath(), audio);

        // A target alias or a different credential at the same URL cannot claim a clip.
        for (String[] binding : new String[][]{{"other", "key1"}, {"local-rust", "key2"}, {"local-rust", ""}}) {
            assertEquals(0, ContinuousRecorder.drainQueueInDir(
                    dir, "local", "http://127.0.0.1:8766", "rust", "inst-1", binding[0], binding[1],
                    (pcm, meta, id, at, tId, mode, rt, url, inst, flush) -> { throw new AssertionError(); }));
        }
        // Drain for local Rust inst-1: only rust1 should match.
        List<String> rust1Uploaded = new ArrayList<>();
        int rust1Count = ContinuousRecorder.drainQueueInDir(
                dir, "local", "http://127.0.0.1:8766", "rust", "inst-1", "local-rust", "key1",
                (pcm, meta, id, at, tId, mode, rt, url, inst, flush) -> {
                    assertTrue(flush);
                    rust1Uploaded.add(id);
                    pcm.delete();
                    meta.delete();
                }
        );
        assertEquals(1, rust1Count);
        assertEquals(List.of("rust1"), rust1Uploaded);
        assertTrue(new File(dir, "100-legacypy.pcm").exists());
        assertTrue(new File(dir, "200-py.pcm").exists());
        assertTrue(new File(dir, "400-rust2.pcm").exists());
        assertTrue(new File(dir, "500-rem1.pcm").exists());
        assertTrue(new File(dir, "600-unbound.pcm").exists());

        // Unbound clips stay queued, including historical Python clips.
        List<String> pyUploaded = new ArrayList<>();
        int pyCount = ContinuousRecorder.drainQueueInDir(
                dir, "local", "http://127.0.0.1:8766", "python", "", "local-python", "key1",
                (pcm, meta, id, at, tId, mode, rt, url, inst, flush) -> {
                    pyUploaded.add(id);
                    pcm.delete();
                    meta.delete();
                }
        );
        assertEquals(0, pyCount);
        assertTrue(new File(dir, "100-legacypy.pcm").exists());
        assertTrue(new File(dir, "200-py.pcm").exists());
        assertTrue(new File(dir, "400-rust2.pcm").exists());
        assertTrue(new File(dir, "500-rem1.pcm").exists());
        assertTrue(new File(dir, "600-unbound.pcm").exists());
    }

    @Test
    public void enforcesExternalAccessAuthGateRules() {
        // Rust missing token or instance_id is always rejected.
        assertFalse(MemoBatonHostService.isAuthReadyForExternalAccess("rust", false, true, "", "inst-1"));
        assertFalse(MemoBatonHostService.isAuthReadyForExternalAccess("rust", true, true, "lk_abc", ""));
        assertFalse(MemoBatonHostService.isAuthReadyForExternalAccess("rust", true, false, "lk_abc", "inst-1"));

        // Rust with valid token + instance_id (+ require_token when running) passes.
        assertTrue(MemoBatonHostService.isAuthReadyForExternalAccess("rust", true, true, "lk_abc", "inst-1"));
        assertTrue(MemoBatonHostService.isAuthReadyForExternalAccess("rust", false, false, "lk_abc", "inst-1"));

        // Legacy runtimes cannot authorize external access, even with credentials.
        assertFalse(MemoBatonHostService.isAuthReadyForExternalAccess("python", true, true, "lk_py", "inst-1"));
        assertFalse(MemoBatonHostService.showRunning(true, "python", true));
    }

    @Test
    public void sanitizesAndPersistsTargetPrefsWithoutTokens() {
        String raw = "{"
                + "\"activeTargetId\":\"rem-1\","
                + "\"targets\":["
                + "  {\"id\":\"local-rust\",\"mode\":\"local\",\"runtime\":\"rust\",\"label\":\"本机 Rust\","
                + "   \"baseUrl\":\"http://127.0.0.1:8766/\",\"token\":\"lk_secret_1\",\"hasToken\":true},"
                + "  {\"id\":\"rem-1\",\"mode\":\"remote\",\"runtime\":\"rust\",\"label\":\"家庭主机\","
                + "   \"baseUrl\":\"https://home.example.com/\",\"instanceId\":\"uuid-home\","
                + "   \"authToken\":\"lk_secret_2\",\"nested\":{\"apiKey\":\"sk-nope\",\"ok\":\"yes\"}},"
                + "  {\"id\":\"\",\"mode\":\"remote\",\"baseUrl\":\"https://ignored.example.com\"}"
                + "]}";

        String sanitized = TargetPrefsStore.sanitizeConfigJson(raw);
        assertFalse(sanitized.contains("lk_secret_1"));
        assertFalse(sanitized.contains("lk_secret_2"));
        assertFalse(sanitized.contains("sk-nope"));
        assertFalse(sanitized.contains("authToken"));
        assertTrue(sanitized.contains("\"hasToken\":true"));
        assertTrue(sanitized.contains("\"baseUrl\":\"https://home.example.com\""));

        TargetPrefsStore.TargetDescriptor active = TargetPrefsStore.findActiveTarget(sanitized);
        assertNotNull(active);
        assertEquals("rem-1", active.id);
        assertEquals("remote", active.mode);
        assertEquals("remote", active.runtime);
        assertEquals("https://home.example.com", active.baseUrl);
        assertEquals("uuid-home", active.instanceId);

        TargetPrefsStore.TargetDescriptor local = TargetPrefsStore.findTarget(sanitized, "local-rust");
        assertNotNull(local);
        assertEquals("local", local.mode);
        assertEquals("rust", local.runtime);

        // Dangling activeTargetId is cleared.
        String dangling = TargetPrefsStore.sanitizeConfigJson(
                "{\"activeTargetId\":\"missing\",\"targets\":[{\"id\":\"a\",\"mode\":\"local\",\"runtime\":\"rust\"}]}");
        assertNull(TargetPrefsStore.findActiveTarget(dangling));

        // Non-http(s) baseUrl is stripped to empty.
        String badUrl = TargetPrefsStore.sanitizeConfigJson(
                "{\"activeTargetId\":\"b\",\"targets\":[{\"id\":\"b\",\"mode\":\"remote\",\"baseUrl\":\"javascript:alert(1)\"}]}");
        assertEquals("", TargetPrefsStore.findActiveTarget(badUrl).baseUrl);

        assertThrows(IllegalArgumentException.class, () -> TargetPrefsStore.sanitizeConfigJson("[1,2,3]"));
        assertThrows(IllegalArgumentException.class, () -> TargetPrefsStore.sanitizeConfigJson("{not-json"));
    }

    @Test
    public void encryptsTokensPerTargetAndIsolatesInternalSlots() throws Exception {
        KeyGenerator gen = KeyGenerator.getInstance("AES");
        gen.init(256);
        SecretKey key = gen.generateKey();

        Map<String, String> backing = new HashMap<>();
        SecureTokenStore.KeyValueStore kv = new SecureTokenStore.KeyValueStore() {
            @Override
            public String getString(String k) {
                return backing.get(k);
            }

            @Override
            public void putString(String k, String v) {
                backing.put(k, v);
            }

            @Override
            public void remove(String k) {
                backing.remove(k);
            }
        };
        SecureTokenStore.TokenCipher cipher = new SecureTokenStore.TokenCipher() {
            @Override
            public String encrypt(String plaintext) throws Exception {
                return SecureTokenStore.encryptWithKey(key, plaintext);
            }

            @Override
            public String decrypt(String encoded) throws Exception {
                return SecureTokenStore.decryptWithKey(key, encoded);
            }
        };

        SecureTokenStore store = new SecureTokenStore(kv, cipher);
        assertTrue(store.put("target-a", "lk_owner_alpha"));
        assertTrue(store.put("target-b", "lk_owner_beta"));
        assertTrue(store.putInternal("rust_local_console_token", "lk_internal_rust"));

        // Plaintext never appears in backing store.
        for (String v : backing.values()) {
            assertFalse(v.contains("lk_owner_alpha"));
            assertFalse(v.contains("lk_owner_beta"));
            assertFalse(v.contains("lk_internal_rust"));
            assertTrue(v.startsWith("v1:"));
        }

        assertEquals("lk_owner_alpha", store.get("target-a"));
        assertEquals("lk_owner_beta", store.get("target-b"));
        assertEquals("lk_internal_rust", store.getInternal("rust_local_console_token"));
        // User target cannot read or overwrite internal slot of same name.
        assertEquals("", store.get("rust_local_console_token"));
        assertNotEquals(store.get("target-a"), store.get("target-b"));

        TargetPrefsStore.TargetDescriptor remote = remote("target-a", "https://home", "inst-1");
        assertEquals("", store.getRemote(remote)); // Legacy id-only slot is never a fallback.
        assertTrue(store.putRemote(remote, "lk_new_server"));
        TargetPrefsStore.TargetDescriptor second = remote("target-b", "https://other", "inst-2");
        TargetPrefsStore.TargetDescriptor newer = remote("target-a2", "https://home", "inst-1");
        assertTrue(store.putRemote(second, "lk_other_server"));
        assertTrue(store.putRemote(newer, "lk_second_identity"));
        SecureTokenStore restarted = new SecureTokenStore(kv, cipher);
        assertEquals("lk_other_server", restarted.getRemote(second));
        assertEquals("lk_second_identity", restarted.getRemote(newer));
        assertEquals("lk_new_server", restarted.getRemote(remote));
        assertEquals("", restarted.getRemote(remote("target-a", "https://other", "inst-1")));
        assertEquals("", restarted.getRemote(remote("target-a", "https://home", "inst-2")));
        assertEquals("", restarted.getRemote(remote("target-a", "https://home", "")));
        assertEquals("", restarted.getRemote(remote("target-b", "https://home", "inst-1")));
        assertFalse(backing.toString().contains("lk_new_server"));
        restarted.clearRemote("target-a");
        assertEquals("lk_second_identity", restarted.getRemote(newer));
        assertEquals("", store.getRemote(remote));

        // Empty value deletes.
        assertTrue(store.put("target-a", "   "));
        assertEquals("", store.get("target-a"));
        assertFalse(store.contains("target-a"));

        // Corrupted ciphertext fails closed to empty string.
        String keyB = SecureTokenStore.storageKey("tok_v1_", "target-b");
        backing.put(keyB, "v1:AAAA:corrupted");
        assertEquals("", store.get("target-b"));

        assertEquals(
                "bearer lk_[REDACTED] failed for lk_[REDACTED]",
                SecureTokenStore.redactTokens("bearer lk_abc123 failed for lk_xyz-99_0")
        );
    }

    @Test
    public void queueMetadataRoundTripPreservesRuntimeAndInstanceId() throws Exception {
        File dir = tmp.getRoot();
        String metaJson = "{\"id\":\"clip1\",\"recorded_at_ms\":1234,"
                + "\"target_mode\":\"local\",\"target_url\":\"http://127.0.0.1:8766\","
                + "\"target_id\":\"local-rust\",\"target_runtime\":\"rust\",\"target_instance_id\":\"inst-9\"}";
        RecordingQueue.persist(dir, "1234-clip1", new byte[]{1, 2}, metaJson);
        String loaded = new String(
                Files.readAllBytes(new File(dir, "1234-clip1.json").toPath()),
                StandardCharsets.UTF_8
        );
        Map<String, Object> parsed = TargetPrefsStore.parseJsonObject(loaded);
        assertEquals("rust", parsed.get("target_runtime"));
        assertEquals("inst-9", parsed.get("target_instance_id"));
        assertEquals("local-rust", parsed.get("target_id"));
    }

    private static TargetPrefsStore.TargetDescriptor remote(String id, String url, String instance) {
        return new TargetPrefsStore.TargetDescriptor(id, "remote", "remote", url, instance);
    }

    @Test public void refusesUnknownRustAndRemoteInstances() {
        String url = "https://example.invalid";
        for (String mode : new String[]{"local", "remote"}) {
            String rt = mode.equals("local") ? "rust" : "remote";
            assertFalse(ContinuousRecorder.matchesQueuedTarget(mode, url, rt, "", mode, url, rt, ""));
        }
    }
}
