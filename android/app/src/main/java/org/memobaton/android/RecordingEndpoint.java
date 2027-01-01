package org.memobaton.android;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.function.Supplier;

/** Verify the instance without a credential before sending any token or PCM. */
final class RecordingEndpoint {
    private static final long INSTANCE_CACHE_TTL_NS = 300_000_000_000L;
    private static final ConcurrentHashMap<String, CachedInstance> INSTANCE_CACHE =
            new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, Object> INSTANCE_LOCKS =
            new ConcurrentHashMap<>();
    private static final ConcurrentHashMap<String, Boolean> ADPCM_SUPPORT =
            new ConcurrentHashMap<>();

    private static final int[] IMA_INDEX_TABLE = {
            -1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8
    };
    private static final int[] IMA_STEP_TABLE = {
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50,
            55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279,
            307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282,
            1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871,
            5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818,
            18500, 20350, 22385, 24623, 27086, 29794, 32767
    };

    static byte[] encodeImaAdpcmS16Le(byte[] pcm) {
        int sampleCount = pcm.length / 2;
        int nibbleBytes = sampleCount > 1 ? ((sampleCount - 1) + 1) / 2 : 0;
        byte[] out = new byte[8 + nibbleBytes];
        out[0] = (byte) (sampleCount & 0xFF);
        out[1] = (byte) ((sampleCount >>> 8) & 0xFF);
        out[2] = (byte) ((sampleCount >>> 16) & 0xFF);
        out[3] = (byte) ((sampleCount >>> 24) & 0xFF);
        out[4] = pcm[0];
        out[5] = pcm[1];
        out[6] = 0; // initial step index
        out[7] = 0; // reserved

        int predictor = (short) ((pcm[0] & 0xFF) | ((pcm[1] & 0xFF) << 8));
        int index = 0;
        int outPos = 8;
        boolean hasLow = false;
        int lowNibble = 0;

        for (int i = 1; i < sampleCount; i++) {
            int sample = (short) ((pcm[i * 2] & 0xFF) | ((pcm[i * 2 + 1] & 0xFF) << 8));
            int diff = sample - predictor;
            int sign = 0;
            if (diff < 0) {
                sign = 8;
                diff = -diff;
            }
            int step = IMA_STEP_TABLE[index];
            int nibble = 0;
            int delta = step >> 3;
            if (diff >= step) {
                nibble |= 4;
                diff -= step;
                delta += step;
            }
            if (diff >= (step >> 1)) {
                nibble |= 2;
                diff -= step >> 1;
                delta += step >> 1;
            }
            if (diff >= (step >> 2)) {
                nibble |= 1;
                delta += step >> 2;
            }
            predictor += (sign != 0) ? -delta : delta;
            if (predictor > 32767) predictor = 32767;
            else if (predictor < -32768) predictor = -32768;
            int code = nibble | sign;
            index += IMA_INDEX_TABLE[code];
            if (index < 0) index = 0;
            else if (index > 88) index = 88;

            if (!hasLow) {
                lowNibble = code;
                hasLow = true;
            } else {
                out[outPos++] = (byte) (lowNibble | (code << 4));
                hasLow = false;
            }
        }
        if (hasLow) {
            out[outPos] = (byte) lowNibble;
        }
        return out;
    }

    private static boolean isLoopbackBase(String base) {
        try {
            String host = new URL(base).getHost();
            return "127.0.0.1".equals(host) || "localhost".equalsIgnoreCase(host)
                    || "::1".equals(host) || "[::1]".equals(host);
        } catch (IOException e) {
            return false;
        }
    }

    private static final class CachedInstance {
        final String id;
        final long fetchedAtNs;
        CachedInstance(String id, long fetchedAtNs) {
            this.id = id;
            this.fetchedAtNs = fetchedAtNs;
        }
    }

    static final class InvalidSample extends IOException {}
    static final class IntakePaused extends IOException {}

    private static HttpURLConnection open(String base, String path) throws IOException {
        URL url = new URL(base);
        if (!MainActivity.isAllowedPairingOrProbeTargetUrl(base)
                || url.getHost().isEmpty() || url.getUserInfo() != null
                || url.getQuery() != null || url.getRef() != null) {
            throw new IOException("后端地址无效");
        }
        boolean isLoopback = isLoopbackBase(base);
        URL target = new URL(base + path);
        HttpURLConnection c = (HttpURLConnection) (isLoopback
                ? target.openConnection(java.net.Proxy.NO_PROXY)
                : target.openConnection());
        c.setInstanceFollowRedirects(false);
        c.setUseCaches(false);
        c.setConnectTimeout(8000);
        c.setReadTimeout(30000);
        return c;
    }

    private static void drainQuietly(InputStream in) {
        if (in == null) return;
        try (InputStream stream = in) {
            byte[] buf = new byte[512];
            int total = 0;
            while (total < 65536 && stream.read(buf) != -1) {
                total += buf.length;
            }
        } catch (IOException ignored) {
        }
    }

    static String instance(String base) throws IOException {
        HttpURLConnection c = open(base, "/api/instance");
        try {
            if (c.getResponseCode() != 200) {
                drainQuietly(c.getErrorStream());
                throw new IOException("无法确认后端实例");
            }
            Map<String, Object> value = readReceipt(c);
            Object id = value.get("instance_id");
            if (!(id instanceof String) || !((String) id).matches("[a-zA-Z0-9_.:-]{1,256}")) {
                throw new IOException("缺少后端实例标识");
            }
            String resolved = (String) id;
            INSTANCE_CACHE.put(base, new CachedInstance(resolved, System.nanoTime()));
            return resolved;
        } catch (IllegalArgumentException e) {
            c.disconnect();
            throw new IOException("实例响应无效");
        } catch (IOException | RuntimeException e) {
            c.disconnect();
            throw e;
        }
    }

    /** Cached single-flight instance lookup to avoid repeated TLS handshakes over high-latency links. */
    static String cachedInstance(String base) throws IOException {
        long now = System.nanoTime();
        CachedInstance cached = INSTANCE_CACHE.get(base);
        if (cached != null && now - cached.fetchedAtNs >= 0 && now - cached.fetchedAtNs < INSTANCE_CACHE_TTL_NS) {
            return cached.id;
        }
        Object lock = INSTANCE_LOCKS.computeIfAbsent(base, k -> new Object());
        synchronized (lock) {
            now = System.nanoTime();
            cached = INSTANCE_CACHE.get(base);
            if (cached != null && now - cached.fetchedAtNs >= 0 && now - cached.fetchedAtNs < INSTANCE_CACHE_TTL_NS) {
                return cached.id;
            }
            return instance(base);
        }
    }

    static void clearCachedInstance(String base) {
        INSTANCE_CACHE.remove(base);
        ADPCM_SUPPORT.remove(base);
    }

    private static Map<String, Object> readReceipt(HttpURLConnection c) throws IOException {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        try (InputStream in = c.getInputStream()) {
            byte[] buffer = new byte[512];
            int n;
            while ((n = in.read(buffer)) != -1) {
                if (bytes.size() + n > 4096) throw new IOException("响应过长");
                bytes.write(buffer, 0, n);
            }
        }
        return TargetPrefsStore.parseJsonObject(
                new String(bytes.toByteArray(), StandardCharsets.UTF_8));
    }

    static void upload(boolean flush, byte[] pcm, String id, long recordedAt, String base, String expected,
                       String credentialId, Supplier<String> currentToken) throws IOException {
        send(flush, pcm, id, recordedAt, base, expected, credentialId, currentToken, false, "");
    }

    static String submitSample(byte[] pcm, String id, String base, String expected,
                               String credentialId, Supplier<String> currentToken, String localOwner) throws IOException {
        if (pcm.length < 96000 || pcm.length > 3840000 || pcm.length % 2 != 0
                || !id.matches("[a-f0-9]{24}")) throw new IOException("声纹样本格式不正确");
        return send(false, pcm, id, 0L, base, expected, credentialId, currentToken, true, localOwner);
    }

    // This route uses the upload principal and rejects revoked devices. No PCM
    // leaves the queue until the original grant has passed the live check.
    private static void checkUpload(String base, String expected, String token) throws IOException {
        HttpURLConnection c = open(base, "/api/recordings/status?client=phone");
        try {
            c.setRequestProperty("Authorization", "Bearer " + token);
            c.setRequestProperty("X-MemoBaton-Instance-Id", expected);
            int code = c.getResponseCode();
            if (code != 200) {
                drainQuietly(c.getErrorStream());
                clearCachedInstance(base);
                throw new ContinuousRecorder.HttpStatusException(code);
            }
            Map<String, Object> status = readReceipt(c);
            Object source = status.get("source_name");
            if (!Boolean.TRUE.equals(status.get("ready")) || !(source instanceof String)
                    || ((String) source).trim().isEmpty()) {
                clearCachedInstance(base);
                throw new IOException("原中心暂未接受录音");
            }
            if (Boolean.TRUE.equals(status.get("adpcm"))) {
                ADPCM_SUPPORT.put(base, Boolean.TRUE);
            }
        } catch (IOException | RuntimeException e) {
            clearCachedInstance(base);
            c.disconnect();
            throw e;
        }
    }

    private static String send(boolean flush, byte[] pcm, String id, long recordedAt, String base, String expected,
                               String credentialId, Supplier<String> currentToken, boolean sample, String localOwner) throws IOException {
        if (expected.isEmpty() || credentialId.isEmpty()) {
            throw new IOException("后端实例未确认");
        }
        String token = currentToken.get();
        if (!credentialId.equals(SecureTokenStore.credentialId(token))) {
            throw new IOException("上传凭据已更改或不可用");
        }
        String liveInstance;
        try {
            liveInstance = cachedInstance(base);
        } catch (IOException e) {
            clearCachedInstance(base);
            throw e;
        }
        if (!expected.equals(liveInstance)) {
            clearCachedInstance(base);
            throw new IOException("后端实例未确认");
        }
        if (!sample) {
            checkUpload(base, expected, token);
            if (!token.equals(currentToken.get())) throw new IOException("补传授权已变化");
        }
        boolean useAdpcm = !isLoopbackBase(base) && pcm.length >= 2
                && Boolean.TRUE.equals(ADPCM_SUPPORT.get(base));
        byte[] wire = useAdpcm ? encodeImaAdpcmS16Le(pcm) : pcm;
        HttpURLConnection c = open(base, sample ? "/api/recordings/voice-sample" : "/api/recordings?client=phone");
        try {
            c.setRequestMethod("POST");
            c.setDoOutput(true);
            c.setFixedLengthStreamingMode(wire.length);
            if (sample && !localOwner.isEmpty()) {
                if (!MemoBatonHostService.LOOPBACK_URL.equals(base)) throw new IOException("本机凭据仅限本机");
                c.setRequestProperty("Authorization", "Bearer " + localOwner);
                c.setRequestProperty("X-MemoBaton-Admin", "1");
                c.setRequestProperty("X-MemoBaton-Recorder", "Bearer " + token);
            } else {
                c.setRequestProperty("Authorization", "Bearer " + token);
            }
            c.setRequestProperty("X-MemoBaton-Instance-Id", expected);
            c.setRequestProperty("Content-Type", useAdpcm ? "audio/x-ima-adpcm" : "application/octet-stream");
            c.setRequestProperty("recording-id", id);
            if (!sample) {
                if (flush) c.setRequestProperty("recording-flush", "1");
                c.setRequestProperty("recorded-at-ms", Long.toString(recordedAt));
                c.setRequestProperty("device-now-ms", Long.toString(System.currentTimeMillis()));
            }
            try (OutputStream out = c.getOutputStream()) {
                if (!token.equals(currentToken.get())) throw new IOException("补传授权已变化");
                out.write(wire);
            }
            int code = c.getResponseCode();
            if (code != (sample ? 200 : 204)) {
                String errHeader = c.getHeaderField("X-MemoBaton-Error");
                drainQuietly(c.getErrorStream());
                clearCachedInstance(base);
                if (sample && code == 400 && "invalid_audio".equals(errHeader)) {
                    throw new InvalidSample();
                }
                if (sample && code == 503 && "recording_paused".equals(errHeader)) {
                    throw new IntakePaused();
                }
                throw new ContinuousRecorder.HttpStatusException(code);
            }
            if (!sample) {
                drainQuietly(c.getInputStream());
                return "";
            }
            Map<String, Object> receipt = readReceipt(c);
            Object pending = receipt.get("pending_id");
            if (!Boolean.TRUE.equals(receipt.get("ok")) || !id.equals(receipt.get("recording_id"))
                    || !(pending instanceof String) || ((String) pending).trim().isEmpty()) {
                throw new IOException("未收到有效的声纹确认编号");
            }
            return (String) pending;
        } catch (IOException | RuntimeException e) {
            c.disconnect();
            throw e;
        }
    }
}
