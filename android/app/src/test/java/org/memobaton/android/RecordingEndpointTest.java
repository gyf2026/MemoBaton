package org.memobaton.android;

import java.io.BufferedReader;
import java.io.File;
import java.util.ArrayList;
import java.util.List;
import java.util.function.Function;
import org.memobaton.android.TargetPrefsStore.TargetDescriptor;
import org.memobaton.android.RecordingRetryJob.Batch;
import java.io.InputStreamReader;
import java.net.ServerSocket;
import java.net.Socket;
import java.util.Map;
import java.util.TreeMap;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.After;
import org.junit.Before;
import org.junit.Test;

import static org.junit.Assert.*;

public class RecordingEndpointTest {
    private static final String TOKEN = "lk_test_only";
    private static final String SAMPLE_ID = "abcdef0123456789abcdef01";
    private static final byte[] SAMPLE = new byte[96000];
    private volatile String receipt = "{\"ok\":true,\"pending_id\":\"sample-a\",\"recording_id\":\"" + SAMPLE_ID + "\"}";
    private static final byte[] AUDIO = {1, 2, 3, 4};
    private ServerSocket server;
    private Thread listener;
    private String base;
    private final AtomicInteger posts = new AtomicInteger();
    private final AtomicInteger redirected = new AtomicInteger();
    private volatile boolean probeAuthenticated;
    private volatile boolean validUpload;
    private volatile boolean flushRequested;
    private volatile String errorHeader = "";
    private volatile int response = 204;
    private interface UploadHook {
        int received(String id, byte[] bytes) throws IOException;
    }
    private volatile UploadHook hook;
    private volatile int statusResponse = 200;
    private volatile String statusBody = "{\"ready\":true,\"source_name\":\"phone\"}";
    private volatile int probeResponse = 200;

    @Before public void start() throws IOException {
        listen(0);
    }

    private void listen(int port) throws IOException {
        server = new ServerSocket();
        server.bind(new InetSocketAddress("127.0.0.1", port));
        base = "http://127.0.0.1:" + server.getLocalPort();
        listener = new Thread(() -> {
            while (!server.isClosed()) {
                try (Socket socket = server.accept()) {
                    socket.setSoTimeout(3000);
                    respond(socket);
                } catch (IOException e) {
                    if (!server.isClosed()) throw new AssertionError(e);
                }
            }
        });
        listener.start();
    }

    private void respond(Socket socket) throws IOException {
        BufferedReader in = new BufferedReader(new InputStreamReader(
                socket.getInputStream(), StandardCharsets.ISO_8859_1));
        String request = in.readLine();
        Map<String, String> headers = new TreeMap<>(String.CASE_INSENSITIVE_ORDER);
        String line;
        while ((line = in.readLine()) != null && !line.isEmpty()) {
            int i = line.indexOf(':');
            headers.put(line.substring(0, i), line.substring(i + 1).trim());
        }
        int status;
        String body = "";
        if (request.startsWith("GET /api/instance ")) {
            if (headers.containsKey("Authorization")) probeAuthenticated = true;
            body = "{\"instance_id\":\"inst-a\"}";
            status = probeResponse;
        } else if (request.startsWith("GET /api/recordings/status?client=phone ")) {
            status = ("Bearer " + TOKEN).equals(headers.get("Authorization"))
                    && "inst-a".equals(headers.get("X-MemoBaton-Instance-Id")) ? statusResponse : 403;
            body = statusBody;
        } else if (request.startsWith("POST /api/recordings/voice-sample ")) {
            posts.incrementAndGet();
            int size = Integer.parseInt(headers.get("Content-Length"));
            char[] chunk = new char[8192];
            for (int left = size; left > 0;) {
                int n = in.read(chunk, 0, Math.min(chunk.length, left));
                if (n <= 0) throw new IOException("truncated sample");
                left -= n;
            }
            validUpload = size == SAMPLE.length && ("Bearer " + TOKEN).equals(headers.get("Authorization"))
                    && "inst-a".equals(headers.get("X-MemoBaton-Instance-Id"))
                    && SAMPLE_ID.equals(headers.get("recording-id"))
                    && "application/octet-stream".equals(headers.get("Content-Type"))
                    && !headers.containsKey("recorded-at-ms");
            status = response;
            body = receipt;
        } else if (request.startsWith("POST /api/recordings?client=phone ")) {
            posts.incrementAndGet();
            flushRequested = "1".equals(headers.get("recording-flush"));
            byte[] bytes = new byte[Integer.parseInt(headers.get("Content-Length"))];
            for (int i = 0; i < bytes.length; i++) bytes[i] = (byte) in.read();
            validUpload = ("Bearer " + TOKEN).equals(headers.get("Authorization"))
                    && "inst-a".equals(headers.get("X-MemoBaton-Instance-Id"))
                    && "clip".equals(headers.get("recording-id"))
                    && java.util.Arrays.equals(AUDIO, bytes);
            status = hook == null ? response : hook.received(headers.get("recording-id"), bytes);
            if (status == 0) return; // Accept the upload, lose the response.
        } else {
            redirected.incrementAndGet();
            status = 204;
        }
        String reply = "HTTP/1.1 " + status + " Test\r\nConnection: close\r\nLocation: " + base
                + "/unexpected\r\n" + errorHeader + "Content-Length: " + body.length() + "\r\n\r\n" + body;
        socket.getOutputStream().write(reply.getBytes(StandardCharsets.UTF_8));
    }

    @After public void stop() throws Exception {
        server.close();
        listener.join(3000);
    }

    private void upload(String expected, String token) throws IOException {
        RecordingEndpoint.upload(false, AUDIO, "clip", 10, base, expected,
                SecureTokenStore.credentialId(TOKEN), () -> token);
    }

    private String submit(String instance, String token, byte[] pcm) throws IOException {
        return RecordingEndpoint.submitSample(pcm, SAMPLE_ID, base, instance,
                SecureTokenStore.credentialId(TOKEN), () -> token, "");
    }

    @Test public void imaAdpcmCompresses10sPcmTo80KbWithExactHeader() {
        int n = 160_000;
        byte[] pcm = new byte[n * 2];
        for (int i = 0; i < n; i++) {
            short v = (short) Math.round(Math.sin(i * 2.0 * Math.PI * 440.0 / 16_000.0) * 12_000.0);
            pcm[i * 2] = (byte) (v & 0xFF);
            pcm[i * 2 + 1] = (byte) ((v >>> 8) & 0xFF);
        }
        byte[] encoded = RecordingEndpoint.encodeImaAdpcmS16Le(pcm);
        assertEquals(80_008, encoded.length);
        int sampleCount = (encoded[0] & 0xFF)
                | ((encoded[1] & 0xFF) << 8)
                | ((encoded[2] & 0xFF) << 16)
                | ((encoded[3] & 0xFF) << 24);
        assertEquals(n, sampleCount);
        assertEquals(pcm[0], encoded[4]);
        assertEquals(pcm[1], encoded[5]);
        assertEquals(0, encoded[6]);
        assertEquals(0, encoded[7]);
        assertArrayEquals(encoded, RecordingEndpoint.encodeImaAdpcmS16Le(pcm));
    }

    @Test public void sampleRejectsUnboundCredentialWrongInstanceAndInvalidPcm() {
        assertThrows(IOException.class, () -> submit("inst-b", TOKEN, SAMPLE));
        assertThrows(IOException.class, () -> submit("inst-a", "rotated", SAMPLE));
        assertThrows(IOException.class, () -> submit("inst-a", TOKEN, AUDIO));
        assertThrows(IOException.class, () -> submit("inst-a", TOKEN, new byte[96001]));
        assertThrows(IOException.class, () -> submit("inst-a", TOKEN, new byte[3840002]));
        assertFalse(probeAuthenticated);
        assertEquals(0, posts.get());
    }

    @Test public void invalidAudioIsDistinctAndOwnerNeverSentToOtherTargets() {
        response = 400;
        assertThrows(IOException.class, () -> RecordingEndpoint.submitSample(SAMPLE, SAMPLE_ID, base, "inst-a",
                SecureTokenStore.credentialId(TOKEN), () -> TOKEN, "local-only"));
        assertEquals(0, posts.get());
        assertThrows(ContinuousRecorder.HttpStatusException.class, () -> submit("inst-a", TOKEN, SAMPLE));
        errorHeader = "X-MemoBaton-Error: invalid_audio\r\n";
        assertThrows(RecordingEndpoint.InvalidSample.class, () -> submit("inst-a", TOKEN, SAMPLE));
    }

    @Test public void pausedSampleRequiresExact503CodeAndManualRetry() throws IOException {
        response = 503;
        assertThrows(ContinuousRecorder.HttpStatusException.class, () -> submit("inst-a", TOKEN, SAMPLE));
        errorHeader = "X-MemoBaton-Error: recording_disabled\r\n";
        assertThrows(ContinuousRecorder.HttpStatusException.class, () -> submit("inst-a", TOKEN, SAMPLE));
        errorHeader = "X-MemoBaton-Error: recording_paused\r\n";
        assertThrows(RecordingEndpoint.IntakePaused.class, () -> submit("inst-a", TOKEN, SAMPLE));
        assertEquals(3, posts.get());
        response = 200;
        assertEquals("sample-a", submit("inst-a", TOKEN, SAMPLE));
    }

    @Test public void sampleRequiresMatchingReviewReceiptAndNeverFollowsRedirects() throws IOException {
        response = 307;
        assertThrows(ContinuousRecorder.HttpStatusException.class, () -> submit("inst-a", TOKEN, SAMPLE));
        assertEquals(0, redirected.get());
        response = 200;
        assertEquals("sample-a", submit("inst-a", TOKEN, SAMPLE));
        assertTrue(validUpload);
        receipt = receipt.replace(SAMPLE_ID, "wrong");
        assertThrows(IOException.class, () -> submit("inst-a", TOKEN, SAMPLE));
        receipt = "{\"ok\":true}";
        assertThrows(IOException.class, () -> submit("inst-a", TOKEN, SAMPLE));
        assertEquals(4, posts.get());
    }

    @Test public void instanceChangeOrCredentialRotationSendsNoAudio() {
        assertThrows(IOException.class, () -> upload("", TOKEN));
        assertThrows(IOException.class, () -> upload("inst-b", TOKEN));
        assertThrows(IOException.class, () -> upload("inst-a", ""));
        assertThrows(IOException.class, () -> upload("inst-a", "lk_replacement"));
        probeResponse = 302;
        assertThrows(IOException.class, () -> upload("inst-a", TOKEN));
        assertFalse(probeAuthenticated);
        assertEquals(0, posts.get());
        assertEquals(0, redirected.get());
    }

    @Test public void retrySwitchDuringCredentialReadKeepsOriginalClipUntilReceipt() throws Exception {
        java.io.File dir = java.nio.file.Files.createTempDirectory("retry-switch").toFile();
        java.io.File pcm = new java.io.File(dir, "10-clip.pcm");
        java.io.File meta = new java.io.File(dir, "10-clip.json");
        RecordingQueue.persist(dir, "10-clip", AUDIO, "{}");
        String key = SecureTokenStore.credentialId(TOKEN);
        java.util.concurrent.atomic.AtomicBoolean active = new java.util.concurrent.atomic.AtomicBoolean(true);
        assertThrows(IOException.class, () -> RecordingQueue.deliver(pcm, meta, bytes ->
                RecordingRetryJob.uploadIfActive(false, bytes, "clip", 10, base, "inst-a", key,
                        active::get, () -> { active.set(false); return TOKEN; })));
        assertEquals(0, posts.get());
        assertTrue(pcm.exists() && meta.exists());
        active.set(true);
        RecordingQueue.deliver(pcm, meta, bytes -> RecordingRetryJob.uploadIfActive(false, bytes,
                "clip", 10, base, "inst-a", key, active::get, () -> TOKEN));
        assertTrue(validUpload);
        assertEquals(1, posts.get());
        assertTrue(dir.delete());
    }

    @Test public void revokedUnreadyOrSwitchedGrantNeverSendsAudio() {
        for (int code : new int[]{401, 403, 409, 307}) {
            statusResponse = code;
            assertThrows(ContinuousRecorder.HttpStatusException.class, () -> upload("inst-a", TOKEN));
        }
        statusResponse = 200;
        AtomicInteger reads = new AtomicInteger();
        assertThrows(IOException.class, () -> RecordingEndpoint.upload(false, AUDIO, "clip", 10, base, "inst-a",
                SecureTokenStore.credentialId(TOKEN), () -> reads.incrementAndGet() == 1 ? TOKEN : ""));
        statusBody = "{\"ready\":false}";
        assertThrows(IOException.class, () -> upload("inst-a", TOKEN));
        assertEquals(0, posts.get());
        assertEquals(0, redirected.get());
    }

    private int drain(java.io.File dir, String target, String instance, String token) throws Exception {
        String key = SecureTokenStore.credentialId(token);
        return ContinuousRecorder.drainQueueInDir(dir, "remote", base, "remote", instance, target, key,
                (pcm, meta, id, at, tid, mode, rt, url, inst, flush) ->
                    RecordingQueue.deliver(pcm, meta, bytes -> RecordingRetryJob.uploadIfActive(
                            flush, bytes, id, at, url, inst, key, () -> true, () -> token)));
    }

    @Test public void manualTailKeepsFlushThroughOfflineRetryAndResume() throws Exception {
        java.io.File dir = java.nio.file.Files.createTempDirectory("manual-tail").toFile();
        String meta = "{\"target_mode\":\"remote\",\"target_runtime\":\"remote\","
                + "\"target_id\":\"first\",\"target_instance_id\":\"inst-a\",\"target_url\":\"" + base
                + "\",\"id\":\"clip\",\"recording_flush\":true,\"credential_id\":\""
                + SecureTokenStore.credentialId(TOKEN) + "\"}";
        RecordingQueue.persist(dir, "10-clip", AUDIO, meta);
        probeResponse = 503;
        assertThrows(IOException.class, () -> drain(dir, "first", "inst-a", TOKEN));
        probeResponse = 200;
        assertEquals(0, drain(dir, "other", "inst-a", TOKEN));
        assertEquals(1, drain(dir, "first", "inst-a", TOKEN));
        assertTrue(validUpload && flushRequested);
        assertEquals(0, drain(dir, "first", "inst-a", TOKEN));
        upload("inst-a", TOKEN);
        assertFalse(flushRequested);
        RecordingQueue.persist(dir, "11-clip", new byte[0], meta);
        assertEquals(1, drain(dir, "first", "inst-a", TOKEN));
        assertTrue(flushRequested);
        assertTrue(dir.delete());
    }

    @Test public void restartAndReturnToOriginalGrantOnlyWithLiveAccessAndReceipt() throws Exception {
        java.io.File dir = java.nio.file.Files.createTempDirectory("original-grant").toFile();
        String meta = "{\"target_mode\":\"remote\",\"target_runtime\":\"remote\","
                + "\"target_id\":\"first\",\"target_instance_id\":\"inst-a\",\"target_url\":\"" + base + "\"";
        RecordingQueue.persist(dir, "10-clip", AUDIO, meta + ",\"id\":\"clip\",\"credential_id\":\""
                + SecureTokenStore.credentialId(TOKEN) + "\"}");
        RecordingQueue.persist(dir, "11-unbound", AUDIO, meta + ",\"id\":\"unbound\"}");
        try {
            RecordingQueue.recover(dir, RecordingQueue.MAX_BYTES);
            assertEquals(0, drain(dir, "second", "inst-b", "other"));
            assertEquals(0, drain(dir, "first", "inst-b", TOKEN));
            assertEquals(0, drain(dir, "new-grant", "inst-a", TOKEN));
            assertEquals(0, drain(dir, "first", "inst-a", "other"));
            statusResponse = 403;
            assertThrows(ContinuousRecorder.HttpStatusException.class, () -> drain(dir, "first", "inst-a", TOKEN));
            assertEquals(0, posts.get());
            statusResponse = 200;
            response = 500;
            assertThrows(ContinuousRecorder.HttpStatusException.class, () -> drain(dir, "first", "inst-a", TOKEN));
            assertTrue(validUpload);
            assertEquals(2, RecordingQueue.totals(dir).count);
            RecordingQueue.recover(dir, RecordingQueue.MAX_BYTES);
            response = 204;
            assertEquals(1, drain(dir, "first", "inst-a", TOKEN));
            assertTrue(validUpload);
            assertEquals(0, drain(dir, "first", "inst-a", TOKEN));
            assertEquals(2, posts.get());
            assertEquals(1, RecordingQueue.totals(dir).count);
            assertTrue(new java.io.File(dir,"11-unbound.pcm").isFile());
        } finally {
            for (java.io.File f : dir.listFiles()) f.delete();
            dir.delete();
        }
    }

    @Test public void backgroundJobReplaysSavedHubAfterDisconnectPauseSwitchAndRestart() throws Exception {
        java.io.File dir = java.nio.file.Files.createTempDirectory("saved-hub").toFile();
        String meta = "{\"target_mode\":\"remote\",\"target_runtime\":\"remote\","
                + "\"target_id\":\"first\",\"target_instance_id\":\"inst-a\",\"target_url\":\"" + base
                + "\",\"id\":\"clip\",\"credential_id\":\"" + SecureTokenStore.credentialId(TOKEN) + "\"}";
        String config = "{\"activeTargetId\":\"second\",\"targets\":["
                + "{\"id\":\"first\",\"mode\":\"remote\",\"runtime\":\"remote\",\"baseUrl\":\"" + base
                + "\",\"instanceId\":\"inst-a\"},{\"id\":\"second\",\"mode\":\"local\"}]}";
        java.util.function.Function<String, TargetPrefsStore.TargetDescriptor> saved =
                id -> TargetPrefsStore.findTarget(config, id);
        java.util.function.BooleanSupplier tick = () -> RecordingRetryJob.retrySaved(
                dir, () -> true, saved, t -> "first".equals(t.id) ? TOKEN : "", new Batch(elapsed::get));
        try {
            RecordingQueue.persist(dir, "10-clip", AUDIO, meta);
            assertFalse(RecordingRetryJob.retrySaved(dir, () -> true, id -> null, t -> TOKEN, new Batch(elapsed::get)));
            assertFalse(RecordingRetryJob.retrySaved(dir, () -> true, saved, t -> "replacement", new Batch(elapsed::get)));
            AtomicInteger checks = new AtomicInteger();
            assertTrue(RecordingRetryJob.retrySaved(dir, () -> true,
                    id -> checks.incrementAndGet() <= 2 ? saved.apply(id) : null, t -> TOKEN, new Batch(elapsed::get)));
            assertEquals(0, posts.get());
            statusResponse = 403;
            assertFalse(tick.getAsBoolean());
            statusResponse = 503;
            assertTrue(tick.getAsBoolean());
            statusResponse = 200;
            int port = server.getLocalPort();
            stop();
            assertTrue(tick.getAsBoolean());
            assertEquals(0, posts.get());
            listen(port);
            RecordingQueue.recover(dir, RecordingQueue.MAX_BYTES);
            response = 500;
            assertTrue(tick.getAsBoolean());
            assertTrue(validUpload);
            assertEquals(1, RecordingQueue.totals(dir).count);
            response = 204;
            validUpload = false;
            assertFalse(tick.getAsBoolean());
            assertTrue(validUpload);
            assertEquals(0, RecordingQueue.totals(dir).count);
            assertFalse(tick.getAsBoolean());
            assertEquals(2, posts.get());
        } finally {
            for (java.io.File f : dir.listFiles()) f.delete();
            dir.delete();
        }
    }

    @Test public void only204IsReceiptAndNoRedirectOrRePairOn401() throws IOException {
        for (int code : new int[]{200, 307, 401, 409, 500}) {
            response = code;
            ContinuousRecorder.HttpStatusException error = assertThrows(
                    ContinuousRecorder.HttpStatusException.class, () -> upload("inst-a", TOKEN));
            assertEquals(code, error.statusCode);
        }
        response = 204;
        upload("inst-a", TOKEN);
        assertTrue(validUpload);
        assertFalse(probeAuthenticated);
        assertEquals(6, posts.get());
        assertEquals(0, redirected.get());
    }

    private File queue;
    private final java.util.concurrent.atomic.AtomicLong elapsed = new java.util.concurrent.atomic.AtomicLong();
    private volatile boolean active = true;
    private final Function<String, TargetDescriptor> saved = id ->
            new TargetDescriptor(id, "remote", "remote", base, "inst-a");

    private void publish(int n, String target, boolean flush) throws IOException {
        publish(n, target, flush, base);
    }

    private void publish(int n, String target, boolean flush, String url) throws IOException {
        String id = String.format(java.util.Locale.ROOT, "%024x", n);
        String meta = "{\"target_mode\":\"remote\",\"target_runtime\":\"remote\","
                + "\"target_id\":\"" + target + "\",\"target_instance_id\":\"inst-a\",\"target_url\":\"" + url
                + "\",\"id\":\"" + id + "\",\"recording_flush\":" + flush + ",\"credential_id\":\""
                + SecureTokenStore.credentialId(TOKEN) + "\"}";
        RecordingQueue.persist(queue, (100 + n) + "-" + id, new byte[]{(byte)n, 0}, meta);
    }

    private void seed(int count) throws IOException {
        queue = java.nio.file.Files.createTempDirectory("remote-batch").toFile();
        for (int i = 1; i <= count; i++) publish(i, "first", i == count);
    }

    private Batch round(boolean expectRetry) {
        Batch batch = new Batch(elapsed::get);
        assertEquals(expectRetry, RecordingRetryJob.retrySaved(queue, () -> active, saved, t -> TOKEN, batch));
        return batch;
    }

    private boolean more(Batch batch) {
        return batch.shouldContinue(RecordingQueue.totals(queue), false, saved, t -> TOKEN);
    }

    private void checkBatches(int count, int perRound, long delay) throws Exception {
        seed(count);
        List<Integer> order = new java.util.concurrent.CopyOnWriteArrayList<>();
        hook = (id, bytes) -> {
            int n = Integer.parseInt(id, 16);
            if (bytes[0] != n || RecordingQueue.totals(queue).count != count - n + 1
                    || flushRequested != (n == count)) return 409;
            order.add(n);
            elapsed.addAndGet(delay);
            return 204;
        };
        for (int remaining = count; remaining > 0;) {
            Batch batch = round(false);
            assertEquals(Math.min(perRound, remaining), batch.sent);
            remaining -= batch.sent;
            assertEquals(remaining > 0, more(batch));
            assertEquals(remaining, queue.listFiles((d, name) -> name.endsWith(".pcm")).length);
            assertEquals(remaining, queue.listFiles((d, name) -> name.endsWith(".json")).length);
            RecordingQueue.recover(queue, RecordingQueue.MAX_BYTES);
        }
        assertFalse(more(round(false)));
        assertEquals(count, posts.get());
        for (int i = 0; i < count; i++) assertEquals(i + 1, order.get(i).intValue());
        assertTrue(queue.delete());
    }

    @Test public void slow17AndFast39RespectTimeAndCountBeforeNextClip() throws Exception {
        checkBatches(17, 3, 7_000L);
        posts.set(0);
        checkBatches(39, 8, 0);
    }

    @Test public void partialFailureBacksOffAndStoppedWorkerKeepsOnlyConfirmedProgress() throws Exception {
        seed(17);
        hook = (id, bytes) -> posts.get() == 4 ? 503 : 204;
        Batch failed = round(true);
        assertEquals(3, failed.sent);
        assertFalse(more(failed));
        assertEquals(14, RecordingQueue.totals(queue).count);
        hook = (id, bytes) -> {
            if (posts.get() == 7) active = false; // Stop while third POST awaits receipt.
            return 204;
        };
        Batch stopped = round(true);
        assertEquals(3, stopped.sent);
        assertEquals(7, posts.get());
        assertEquals(11, RecordingQueue.totals(queue).count);
        RecordingQueue.recover(queue, RecordingQueue.MAX_BYTES);
        active = true;
        assertTrue(more(round(false)));
        assertFalse(more(round(false)));
        assertEquals(18, posts.get());
        assertTrue(queue.delete());
    }

    @Test public void lostReceiptReplaysOnlyUnconfirmedIdAndPayload() throws Exception {
        seed(5);
        Map<String, Byte> accepted = new java.util.concurrent.ConcurrentHashMap<>();
        hook = (id, bytes) -> {
            Byte previous = accepted.putIfAbsent(id, bytes[0]);
            if (previous != null && previous != bytes[0]) return 409;
            return posts.get() == 4 ? 0 : 204;
        };
        assertEquals(3, round(true).sent);
        assertEquals(2, round(false).sent);
        assertEquals(5, accepted.size());
        assertEquals(6, posts.get());
        assertTrue(queue.delete());
    }

    @Test public void latePublicationAndRevokedOrReplacedGrantDoNotSpin() throws Exception {
        seed(1);
        hook = (id, bytes) -> {
            if (posts.get() == 1) publish(2, "first", true);
            return 204;
        };
        Batch tail = round(false);
        assertFalse(more(tail));
        RecordingQueue.Totals remaining = RecordingQueue.totals(queue);
        assertTrue(tail.shouldContinue(remaining, true, saved, t -> TOKEN));
        assertFalse(tail.shouldContinue(remaining, true, saved, t -> "changed"));
        assertFalse(tail.shouldContinue(remaining, true, id -> null, t -> TOKEN));
        statusResponse = 403;
        Batch denied = round(false);
        assertEquals(0, denied.sent);
        assertFalse(denied.shouldContinue(remaining, true, saved, t -> TOKEN));
        assertEquals(1, posts.get());
        statusResponse = 200;
        assertEquals(1, round(false).sent);
        assertTrue(flushRequested);
        assertTrue(queue.delete());
    }

    @Test public void alreadyLeasedClipStaysWithRecorderUntilReceipt() throws Exception {
        seed(2);
        File pcm = RecordingQueue.listClipsOldestFirst(queue)[0];
        File json = new File(queue, pcm.getName().replace(".pcm", ".json"));
        RecordingQueue.deliver(pcm, json, data -> {
            assertEquals(0, round(true).sent);
            assertEquals(0, posts.get());
            assertEquals(2, RecordingQueue.totals(queue).count);
        });
        assertEquals(1, round(false).sent);
        assertTrue(flushRequested);
        assertTrue(queue.delete());
    }

    @Test public void schedulerHandoffIgnoresRetiringIdAndDeduplicatesWakeups() {
        RecordingRetryJob.Slots slots = new RecordingRetryJob.Slots();
        java.util.Set<Integer> pending = new java.util.HashSet<>();
        List<Integer> submissions = new ArrayList<>();
        java.util.function.IntPredicate submit = id -> {
            submissions.add(id);
            return pending.add(id);
        };
        assertTrue(slots.enqueue(0, pending::contains, submit));
        assertTrue(slots.enqueue(4102, pending::contains, submit));
        slots.retiring = 4102;
        assertTrue(slots.enqueue(0, pending::contains, submit));
        // Even if the previous 4102 is still visible, replace its stale entry.
        assertTrue(slots.enqueue(4104, pending::contains, id -> {
            submissions.add(id);
            return true;
        }));
        assertEquals(java.util.Arrays.asList(4102, 4104, 4102), submissions);
        pending.remove(4104);
        assertFalse(slots.enqueue(4102, pending::contains, id -> false));
    }

    @Test public void twoSavedHubsShareBudgetWithoutSendingRevokedAudioElsewhere() throws Exception {
        RecordingEndpointTest second = new RecordingEndpointTest();
        second.start();
        try {
            seed(9);
            publish(10, "second", true, second.base);
            Function<String, TargetDescriptor> hubs = id -> id.equals("first") ? saved.apply(id)
                    : new TargetDescriptor(id, "remote", "remote", second.base, "inst-a");
            second.statusResponse = 403;
            Batch first = new Batch(elapsed::get);
            assertFalse(RecordingRetryJob.retrySaved(queue, () -> true, hubs, t -> TOKEN, first));
            assertEquals(8, first.sent);
            assertTrue(first.shouldContinue(RecordingQueue.totals(queue), false, hubs, t -> TOKEN));
            Batch last = new Batch(elapsed::get);
            assertFalse(RecordingRetryJob.retrySaved(queue, () -> true, hubs, t -> TOKEN, last));
            assertEquals(1, last.sent);
            assertFalse(last.shouldContinue(RecordingQueue.totals(queue), true, hubs, t -> TOKEN));
            assertEquals(9, posts.get());
            assertEquals(0, second.posts.get());
            assertEquals(1, RecordingQueue.totals(queue).count);
            second.statusResponse = 200;
            assertFalse(RecordingRetryJob.retrySaved(queue, () -> true, hubs, t -> TOKEN, new Batch(elapsed::get)));
            assertEquals(1, second.posts.get());
            assertTrue(second.flushRequested);
            assertTrue(queue.delete());
        } finally {
            second.stop();
        }
    }

    @Test public void budgetDoesNotWakeForReplacedGrantOrUnchangedIneligibleQueue() throws Exception {
        seed(9);
        Batch batch = round(false);
        assertEquals(8, batch.sent);
        RecordingQueue.Totals left = RecordingQueue.totals(queue);
        assertFalse(batch.shouldContinue(left, false, saved, t -> "rotated"));
        assertFalse(batch.shouldContinue(left, false, id -> null, t -> TOKEN));
        Batch idle = new Batch(elapsed::get);
        assertFalse(RecordingRetryJob.retrySaved(queue, () -> true, id -> null, t -> TOKEN, idle));
        assertFalse(idle.shouldContinue(left, true, saved, t -> TOKEN));
        publish(10, "first", true);
        assertTrue(idle.shouldContinue(RecordingQueue.totals(queue), true, saved, t -> TOKEN));
        assertEquals(2, round(false).sent);
        assertTrue(queue.delete());
    }
}
