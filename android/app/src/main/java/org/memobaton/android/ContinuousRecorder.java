package org.memobaton.android;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.util.Log;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Continuous 16kHz 16-bit mono PCM background recorder owned by MemoBatonHostService.
 * Emits up to 10-second chunks, flushes all complete samples on pause/stop, handles
 * AudioFocus interruptions, and uploads/queues clips bound strictly to the
 * active target snapshotted when capture starts.
 */
public final class ContinuousRecorder {
    public static final int SAMPLE_RATE = 16000;
    public static final int BYTES_PER_SAMPLE = 2;
    public static final int CHUNK_SECONDS = 10;
    public static final int CHUNK_BYTES = SAMPLE_RATE * BYTES_PER_SAMPLE * CHUNK_SECONDS;
    public static final int MIN_FLUSH_BYTES = BYTES_PER_SAMPLE;

    public static final String STATE_IDLE = "idle";
    public static final String STATE_RECORDING = "recording";
    public static final String STATE_PAUSED = "paused";
    public static final String STATE_INTERRUPTED = "interrupted";
    public static final String STATE_ERROR = "error";

    public static final String QUEUE_DIR_NAME = "recording-queue";
    public static final int QUEUE_MAX_FILES = RecordingQueue.MAX_FILES;
    public static final long QUEUE_MAX_BYTES = RecordingQueue.MAX_BYTES;
    public static final long QUEUE_MAX_DURATION_SECONDS = RecordingQueue.MAX_DURATION_SECONDS;
    private static final long RETRY_INTERVAL_SECONDS = 15L;
    private static final String TAG = "MemoBatonRecorder";

    public static final class Snapshot {
        public final String state;
        public final int clipsUploaded;
        public final int clipsQueued;
        public final String lastError;
        public final String targetMode;
        public final String targetUrl;
        public final String targetId;
        public final String targetRuntime;
        public final String targetInstanceId;

        Snapshot(String state, int clipsUploaded, int clipsQueued, String lastError,
                 String targetMode, String targetUrl) {
            this(state, clipsUploaded, clipsQueued, lastError, targetMode, targetUrl, "", "", "");
        }

        Snapshot(String state, int clipsUploaded, int clipsQueued, String lastError,
                 String targetMode, String targetUrl,
                 String targetId, String targetRuntime, String targetInstanceId) {
            this.state = state;
            this.clipsUploaded = clipsUploaded;
            this.clipsQueued = clipsQueued;
            this.lastError = lastError == null ? "" : lastError;
            this.targetMode = targetMode == null ? "" : targetMode;
            this.targetUrl = targetUrl == null ? "" : targetUrl;
            this.targetId = targetId == null ? "" : targetId;
            this.targetRuntime = targetRuntime == null ? "" : targetRuntime;
            this.targetInstanceId = targetInstanceId == null ? "" : targetInstanceId;
        }
    }

    public interface Listener {
        void onStateChanged(Snapshot snapshot);
    }

    interface TokenSource {
        String current(String targetId, String mode, String runtime, String url, String instance);
    }

    interface ClipUploader {
        void upload(
                File pcmFile,
                File metaFile,
                String clipId,
                long recordedAtMs,
                String targetId,
                String targetMode,
                String targetRuntime,
                String targetUrl,
                String targetInstanceId,
                boolean flush
        ) throws Exception;
    }

    public static final class HttpStatusException extends IllegalStateException {
        public final int statusCode;

        public HttpStatusException(int statusCode) {
            super("HTTP " + statusCode);
            this.statusCode = statusCode;
        }
    }

    private final Context context;
    private final AudioManager audioManager;
    private final Listener listener;
    private final TokenSource tokenSource;
    private final File queueDir;
    private final Object lock = new Object();
    private final ScheduledExecutorService uploader = Executors.newSingleThreadScheduledExecutor(r -> {
        Thread t = new Thread(r, "memobaton-recording-uploader");
        t.setDaemon(true);
        return t;
    });
    private final AtomicInteger clipsUploaded = new AtomicInteger(0);
    private final AtomicInteger evictedClips = new AtomicInteger(0);
    private final AtomicInteger diskEvictions = new AtomicInteger(0);
    private volatile String state = STATE_IDLE;
    private volatile String lastError = "";
    private volatile String targetMode = "";
    private volatile String targetUrl = "";
    private volatile String targetId = "";
    private volatile String targetRuntime = "";
    private volatile String targetInstanceId = "";
    private volatile String targetToken = "";
    private volatile boolean sessionActive;
    private volatile boolean pausedByFocus;
    private volatile boolean captureRunning;
    private volatile boolean released;
    private volatile Thread captureThread;
    // A delayed finally block belongs to its original capture, even after resume.
    private AtomicBoolean manualFlush = new AtomicBoolean();
    private volatile long capturedBytes;
    private volatile boolean silenced;
    private volatile boolean receivingAudio;

    boolean isReceivingAudio() {
        return captureRunning && receivingAudio;
    }

    boolean isSilenced() {
        return captureRunning && silenced;
    }

    static boolean systemMuted(AudioRecord mic, AudioManager audio) {
        if (audio != null && audio.isMicrophoneMute()) return true;
        if (android.os.Build.VERSION.SDK_INT >= 29) {
            android.media.AudioRecordingConfiguration config = mic.getActiveRecordingConfiguration();
            return config != null && config.isClientSilenced();
        }
        return false;
    }

    // Some older devices return zero-filled PCM instead of exposing a mute flag.
    static boolean allZero(byte[] pcm, int length) {
        for (int i = 0; i < length; i++) {
            if (pcm[i] != 0) return false;
        }
        return true;
    }


    long elapsedMs() {
        return capturedBytes * 1000L / (SAMPLE_RATE * BYTES_PER_SAMPLE);
    }
    private AudioFocusRequest focusRequest;
    private ScheduledFuture<?> retryTask;

    private final AudioManager.OnAudioFocusChangeListener focusListener = this::onFocusChange;

    private void onFocusChange(int focusChange) {
        Thread toJoin = null;
        synchronized (lock) {
            if (!sessionActive) return;
            if (focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT
                    || focusChange == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK) {
                if (STATE_RECORDING.equals(state)) {
                    Log.i(TAG, "AudioFocus transient loss (" + focusChange + "), pausing recorder");
                    pausedByFocus = true;
                    toJoin = requestStopCaptureLocked(STATE_INTERRUPTED, "");
                }
            } else if (focusChange == AudioManager.AUDIOFOCUS_GAIN) {
                if (pausedByFocus) {
                    Log.i(TAG, "AudioFocus regained, resuming recorder");
                    pausedByFocus = false;
                    startCaptureLoopLocked();
                }
            } else if (focusChange == AudioManager.AUDIOFOCUS_LOSS) {
                Log.i(TAG, "AudioFocus permanently lost, pausing recorder");
                pausedByFocus = false;
                toJoin = requestStopCaptureLocked(STATE_PAUSED, NativeStrings.get(context, R.string.audio_focus));
            }
        }
        joinQuietly(toJoin);
    }

    ContinuousRecorder(Context context, Listener listener, TokenSource tokenSource) {
        this.context = context.getApplicationContext();
        this.audioManager = (AudioManager) this.context.getSystemService(Context.AUDIO_SERVICE);
        this.listener = listener;
        this.tokenSource = tokenSource;
        this.queueDir = queueDir(this.context.getFilesDir());
        String[] queued = queueDir.list();
        if (queued != null && queued.length == 0) return;
        scheduleUploadTask(() -> {
            try {
                int recovered = RecordingQueue.recover(queueDir, RecordingQueue.MAX_BYTES);
                if (recovered > 0) {
                    evictedClips.addAndGet(recovered);
                    notifyListener();
                }
            } catch (IOException e) {
                lastError = NativeStrings.get(context, R.string.cache_cleanup);
                notifyListener();
            }
        });
    }

    public static File queueDir(File filesDir) {
        File dir = new File(filesDir, QUEUE_DIR_NAME);
        if (!dir.exists()) {
            dir.mkdirs();
        }
        return dir;
    }

    public static File queueMetaFile(File filesDir, long recordedAt, String id) {
        return new File(queueDir(filesDir), recordedAt + "-" + id + ".json");
    }

    public static int countQueuedClips(File filesDir) {
        return RecordingQueue.totals(queueDir(filesDir)).count;
    }

    public static long queuedBytes(File filesDir) {
        return RecordingQueue.queuedBytes(queueDir(filesDir));
    }

    public static long queuedDurationSeconds(File filesDir) {
        return RecordingQueue.queuedDurationSeconds(queueDir(filesDir));
    }

    public int getEvictedClips() {
        return evictedClips.get();
    }

    int getDiskEvictions() { return diskEvictions.get(); }

    public Snapshot snapshot() {
        return new Snapshot(
                state,
                clipsUploaded.get(),
                countQueuedClips(context.getFilesDir()),
                lastError,
                targetMode,
                targetUrl,
                targetId,
                targetRuntime,
                targetInstanceId
        );
    }

    public boolean isRecording() {
        return STATE_RECORDING.equals(state);
    }

    public boolean isSessionActive() {
        return sessionActive;
    }

    public void start(
            String mode,
            String url,
            String token,
            String targetId,
            String targetRuntime,
            String targetInstanceId
    ) {
        String normalizedMode = normalizeMode(mode);
        String normalizedUrl = normalizeUrl(url);
        String normalizedId = cleanText(targetId);
        String normalizedRuntime = normalizeRuntime(normalizedMode, targetRuntime);
        String normalizedInstance = cleanText(targetInstanceId);
        String cleanToken = token != null ? token.trim() : "";
        if (normalizedUrl.isEmpty() || normalizedInstance.isEmpty() || normalizedId.isEmpty() || cleanToken.isEmpty()) {
            synchronized (lock) {
                state = STATE_ERROR;
                lastError = NativeStrings.get(context, R.string.confirm_target);
            }
            notifyListener();
            return;
        }
        synchronized (lock) {
            if (released) return;
            if (sessionActive) return;
            capturedBytes = 0;
            this.targetMode = normalizedMode;
            this.targetUrl = normalizedUrl;
            this.targetId = normalizedId;
            this.targetRuntime = normalizedRuntime;
            this.targetInstanceId = normalizedInstance;
            this.targetToken = cleanToken;
            sessionActive = true;
            pausedByFocus = false;
            lastError = "";
            if (!requestAudioFocusLocked()) {
                Log.w(TAG, "AudioFocus request denied; proceeding cautiously or pausing");
            }
            ensureRetryLoopLocked();
            startCaptureLoopLocked();
        }
        // Kick an immediate drain for any previously queued clips bound to this exact target.
        scheduleUploadTask(() -> drainQueueForTarget(
                normalizedMode, normalizedUrl, cleanToken, normalizedId, normalizedRuntime, normalizedInstance));
    }

    private void requestManualFlushLocked() {
        if (manualFlush.getAndSet(true)) return;
        if (captureThread == null) {
            // Focus loss already published the last PCM before the user stopped.
            submitClip(true, new byte[0], System.currentTimeMillis(), targetMode, targetUrl,
                    targetToken, targetId, targetRuntime, targetInstanceId);
        }
    }

    public void pause() {
        Thread toJoin;
        synchronized (lock) {
            if (!sessionActive) return;
            pausedByFocus = false;
            requestManualFlushLocked();
            toJoin = requestStopCaptureLocked(STATE_PAUSED, "");
        }
        joinQuietly(toJoin);
    }

    public void resume() {
        String drainMode;
        String drainUrl;
        String drainToken;
        String drainId;
        String drainRuntime;
        String drainInstance;
        synchronized (lock) {
            if (released || !sessionActive) return;
            if (targetUrl.isEmpty()) {
                state = STATE_ERROR;
                lastError = NativeStrings.get(context, R.string.no_upload);
                notifyListener();
                return;
            }
            pausedByFocus = false;
            lastError = "";
            requestAudioFocusLocked();
            ensureRetryLoopLocked();
            startCaptureLoopLocked();
            drainMode = targetMode;
            drainUrl = targetUrl;
            drainToken = targetToken;
            drainId = targetId;
            drainRuntime = targetRuntime;
            drainInstance = targetInstanceId;
        }
        scheduleUploadTask(() -> drainQueueForTarget(
                drainMode, drainUrl, drainToken, drainId, drainRuntime, drainInstance));
    }

    /**
     * Resumes an active paused/interrupted session when target matches, or starts a fresh
     * capture session if no session is active (e.g. after process restart) or target changed.
     */
    public void resumeOrStart(
            String mode,
            String url,
            String token,
            String targetId,
            String targetRuntime,
            String targetInstanceId
    ) {
        String normalizedMode = normalizeMode(mode);
        String normalizedUrl = normalizeUrl(url);
        String normalizedId = cleanText(targetId);
        String normalizedRuntime = normalizeRuntime(normalizedMode, targetRuntime);
        String normalizedInstance = cleanText(targetInstanceId);
        String cleanToken = token != null ? token.trim() : "";
        boolean canResume;
        synchronized (lock) {
            if (released) return;
            canResume = sessionActive
                    && normalizedMode.equals(this.targetMode)
                    && !normalizedUrl.isEmpty()
                    && normalizedUrl.equals(this.targetUrl)
                    && normalizedRuntime.equals(this.targetRuntime)
                    && normalizedInstance.equals(this.targetInstanceId)
                    && normalizedId.equals(this.targetId);
            if (sessionActive && (!canResume || !cleanToken.equals(this.targetToken))) {
                lastError = NativeStrings.get(context, R.string.target_changed);
                notifyListener();
                return;
            }
        }
        if (canResume) {
            resume();
        } else {
            start(normalizedMode, normalizedUrl, cleanToken, normalizedId, normalizedRuntime, normalizedInstance);
        }
    }

    public void stop() {
        stop(false);
    }

    public void stop(boolean manual) {
        Thread toJoin;
        synchronized (lock) {
            if (manual && sessionActive) requestManualFlushLocked();
            sessionActive = false;
            pausedByFocus = false;
            toJoin = requestStopCaptureLocked(STATE_IDLE, "");
            abandonAudioFocusLocked();
            if (retryTask != null) {
                retryTask.cancel(false);
                retryTask = null;
            }
        }
        joinQuietly(toJoin);
        if ("remote".equals(targetMode)) RecordingRetryJob.schedule(context);
    }

    public void triggerDrain(
            String mode,
            String url,
            String token,
            String targetId,
            String targetRuntime,
            String targetInstanceId
    ) {
        final String m = normalizeMode(mode);
        final String u = normalizeUrl(url);
        final String t = token != null ? token.trim() : "";
        final String id = cleanText(targetId);
        final String rt = normalizeRuntime(m, targetRuntime);
        final String inst = cleanText(targetInstanceId);
        if (u.isEmpty()) return;
        scheduleUploadTask(() -> drainQueueForTarget(m, u, t, id, rt, inst));
    }

    // The service can drop the microphone immediately, but should not
    // interrupt its own final POST. The JobScheduler remains the fallback.
    void afterUploads(Runnable task) {
        scheduleUploadTask(task);
    }

    public void release() {
        synchronized (lock) {
            released = true;
        }
        stop();
        // Never block the service main thread on a remote HTTP timeout.
        uploader.shutdownNow();
    }

    private void scheduleUploadTask(Runnable task) {
        if (released || uploader.isShutdown()) return;
        try {
            uploader.execute(task);
        } catch (Exception e) {
            Log.w(TAG, "failed to schedule upload task", e);
        }
    }

    private void ensureRetryLoopLocked() {
        if (retryTask != null && !retryTask.isCancelled()) return;
        if (released || uploader.isShutdown()) return;
        retryTask = uploader.scheduleWithFixedDelay(() -> {
            String m = targetMode;
            String u = targetUrl;
            String t = targetToken;
            String id = targetId;
            String rt = targetRuntime;
            String inst = targetInstanceId;
            if (!u.isEmpty()) {
                drainQueueForTarget(m, u, t, id, rt, inst);
            }
        }, RETRY_INTERVAL_SECONDS, RETRY_INTERVAL_SECONDS, TimeUnit.SECONDS);
    }

    private void startCaptureLoopLocked() {
        if (captureRunning && captureThread != null && captureThread.isAlive()) {
            state = STATE_RECORDING;
            notifyListener();
            return;
        }
        final String snapMode = targetMode;
        final String snapUrl = targetUrl;
        final String snapToken = targetToken;
        final String snapId = targetId;
        final String snapRuntime = targetRuntime;
        final String snapInstance = targetInstanceId;
        silenced = false;
        receivingAudio = false;
        captureRunning = true;
        state = STATE_RECORDING;
        final AtomicBoolean flush = manualFlush = new AtomicBoolean();
        Thread t = new Thread(
                () -> runCaptureLoop(flush, snapMode, snapUrl, snapToken, snapId, snapRuntime, snapInstance),
                "memobaton-continuous-recorder"
        );
        t.setDaemon(true);
        captureThread = t;
        t.start();
        notifyListener();
    }

    private Thread requestStopCaptureLocked(String nextState, String errorText) {
        captureRunning = false;
        Thread t = captureThread;
        captureThread = null;
        if (t != null) {
            t.interrupt();
        }
        state = nextState;
        lastError = errorText == null ? "" : errorText;
        notifyListener();
        return t;
    }

    private static void joinQuietly(Thread t) {
        if (t != null && t != Thread.currentThread()) {
            try {
                t.join(1500);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }
    }

    // Match desktop capture. Move a hard cut into a nearby 200 ms pause.
    static int pauseBoundary(byte[] pcm) {
        final int frame = SAMPLE_RATE * BYTES_PER_SAMPLE / 50;
        int quiet = 0;
        for (int i = 0; i < 75 && (i + 1) * frame <= pcm.length; i++) {
            long power = 0;
            int end = pcm.length - i * frame;
            for (int j = end - frame; j < end; j += 2) {
                int sample = (pcm[j] & 255) | (pcm[j + 1] << 8);
                power += sample * sample;
            }
            quiet = power < 100 * 100 * 320 ? quiet + 1 : 0;
            if (quiet == 10) {
                if (i == 9) break;
                return pcm.length - (i + 1 - 5) * frame;
            }
        }
        return pcm.length;
    }

    private void runCaptureLoop(
            AtomicBoolean flush,
            String snapMode,
            String snapUrl,
            String snapToken,
            String snapId,
            String snapRuntime,
            String snapInstance
    ) {
        int minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        if (minBuf <= 0) {
            failCapture(NativeStrings.get(context, R.string.unsupported_audio));
            return;
        }
        int bufSize = Math.max(minBuf * 2, SAMPLE_RATE * BYTES_PER_SAMPLE);
        AudioRecord record = null;
        ByteArrayOutputStream chunk = new ByteArrayOutputStream(CHUNK_BYTES);
        long chunkStartedAt = System.currentTimeMillis();
        try {
            record = new AudioRecord(
                    MediaRecorder.AudioSource.MIC,
                    SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                    bufSize
            );
            if (record.getState() != AudioRecord.STATE_INITIALIZED) {
                failCapture(NativeStrings.get(context, R.string.mic_init));
                return;
            }
            record.startRecording();
            if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) {
                failCapture(NativeStrings.get(context, R.string.mic_start));
                return;
            }
            byte[] readBuf = new byte[Math.min(bufSize, 8192)];
            int consecutiveZeroBytes = 0;
            long nextCheck = 0;
            while (captureRunning && captureThread == Thread.currentThread() && !Thread.currentThread().isInterrupted()) {
                int remaining = CHUNK_BYTES - chunk.size();
                int toRead = Math.min(readBuf.length, remaining);
                int read = record.read(readBuf, 0, toRead);
                if (read > 0) {
                    if (chunk.size() == 0) {
                        chunkStartedAt = System.currentTimeMillis() - read / 32;
                    }
                    // Keep even byte alignment for 16-bit PCM.
                    int usable = read & ~1;
                    if (usable > 0) {
                        chunk.write(readBuf, 0, usable);
                        if (captureThread == Thread.currentThread()) {
                            capturedBytes += usable;
                            consecutiveZeroBytes = allZero(readBuf, usable)
                                    ? Math.min(32000, consecutiveZeroBytes + usable) : 0;
                            if (capturedBytes >= nextCheck) {
                                boolean muted = systemMuted(record, audioManager) || consecutiveZeroBytes >= 32000;
                                synchronized (lock) {
                                    if (captureThread != Thread.currentThread()) break;
                                    silenced = muted;
                                    boolean receiving = !muted;
                                    if (receivingAudio != receiving) {
                                        receivingAudio = receiving;
                                        notifyListener();
                                    }
                                }
                                nextCheck = capturedBytes + 16000;
                            }
                        }
                    }
                    if (chunk.size() >= CHUNK_BYTES) {
                        byte[] full = chunk.toByteArray();
                        int cut = pauseBoundary(full);
                        submitClip(false, cut == full.length ? full : Arrays.copyOf(full, cut),
                                chunkStartedAt, snapMode, snapUrl, snapToken, snapId, snapRuntime, snapInstance);
                        chunk.reset();
                        chunk.write(full, cut, full.length - cut);
                        chunkStartedAt += cut / 32;
                    }
                } else if (read < 0) {
                    failCapture(NativeStrings.get(context, R.string.audio_read, read));
                    break;
                }
            }
        } catch (SecurityException e) {
            failCapture(NativeStrings.get(context, R.string.mic_missing));
        } catch (Throwable e) {
            if (captureRunning) {
                Log.e(TAG, "capture loop error", e);
                failCapture(NativeStrings.get(context, R.string.audio_error, e.getClass().getSimpleName()));
            }
        } finally {
            if (record != null) {
                try {
                    if (record.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                        record.stop();
                    }
                } catch (Throwable ignored) {
                }
                try {
                    record.release();
                } catch (Throwable ignored) {
                }
            }
            // Immediately flush remaining complete samples on pause/stop/interruption.
            boolean manual = flush.get();
            if (manual || chunk.size() >= MIN_FLUSH_BYTES) {
                long at = chunk.size() == 0 ? System.currentTimeMillis() : chunkStartedAt;
                submitClip(manual, chunk.toByteArray(), at, snapMode, snapUrl, snapToken,
                        snapId, snapRuntime, snapInstance);
            }
        }
    }

    private void failCapture(String reason) {
        synchronized (lock) {
            if (captureThread != null && captureThread != Thread.currentThread()) return;
            captureRunning = false;
            captureThread = null;
            state = STATE_ERROR;
            pausedByFocus = false;
            sessionActive = false;
            abandonAudioFocusLocked();
            if (retryTask != null) {
                retryTask.cancel(false);
                retryTask = null;
            }
            lastError = reason == null ? NativeStrings.get(context, R.string.rec_error) : reason;
        }
        if ("remote".equals(targetMode)) RecordingRetryJob.schedule(context);
        notifyListener();
    }

    private void submitClip(
            boolean flush,
            byte[] pcm,
            long recordedAtMs,
            String snapMode,
            String snapUrl,
            String snapToken,
            String snapId,
            String snapRuntime,
            String snapInstance
    ) {
        if (pcm == null || (!flush && pcm.length < MIN_FLUSH_BYTES)) return;
        // Enforce even byte count.
        final byte[] payload = (pcm.length & 1) == 0 ? pcm : Arrays.copyOf(pcm, pcm.length - 1);
        final String clipId = UUID.randomUUID().toString().replace("-", "").substring(0, 24);
        final String cleanMode = normalizeMode(snapMode);
        final String cleanUrl = normalizeUrl(snapUrl);
        final String cleanId = cleanText(snapId);
        final String cleanRuntime = normalizeRuntime(cleanMode, snapRuntime);
        final String cleanInstance = cleanText(snapInstance);
        try {
            JSONObject meta = new JSONObject();
            meta.put("id", clipId);
            if (flush) meta.put("recording_flush", true);
            meta.put("recorded_at_ms", recordedAtMs);
            meta.put("target_mode", cleanMode);
            meta.put("target_url", cleanUrl);
            meta.put("target_id", cleanId);
            meta.put("target_runtime", cleanRuntime);
            meta.put("target_instance_id", cleanInstance);
            meta.put("credential_id", SecureTokenStore.credentialId(snapToken));
            RecordingQueue.Roll roll = RecordingQueue.append(queueDir, recordedAtMs + "-" + clipId,
                    payload, meta.toString(), RecordingQueue.MAX_BYTES, RecordingQueue.MIN_FREE_DISK_HEADROOM_BYTES);
            if (roll.count() > 0) {
                evictedClips.addAndGet(roll.count());
                diskEvictions.addAndGet(roll.space);
                Log.i(TAG, "Offline clips evicted by duration=" + roll.duration + ", disk=" + roll.space);
            }
        } catch (RecordingQueue.CleanupPending e) {
            failCapture(NativeStrings.get(context, R.string.rec_saved));
            return;
        } catch (Exception e) {
            failCapture(NativeStrings.get(context, R.string.rec_unsaved));
            return;
        }
        notifyListener();
        // When released or stopping without an explicit remote flush, defer upload to
        // JobScheduler; never call triggerDrain after release.
        if ("remote".equals(cleanMode) && (released || (!sessionActive && !flush))) {
            RecordingRetryJob.schedule(context);
            return;
        }
        if (released) {
            return;
        }
        triggerDrain(cleanMode, cleanUrl, snapToken, cleanId, cleanRuntime, cleanInstance);
    }

    static boolean matchesQueuedTarget(
            String clipMode,
            String clipUrl,
            String clipRuntime,
            String clipInstanceId,
            String activeMode,
            String activeUrl,
            String activeRuntime,
            String activeInstanceId
    ) {
        if (!"local".equals(clipMode) && !"remote".equals(clipMode)) return false;
        String cMode = normalizeMode(clipMode.trim());
        String aMode = normalizeMode(activeMode);
        if (!aMode.equals(cMode)) return false;

        String cUrl = normalizeUrl(clipUrl);
        String aUrl = normalizeUrl(activeUrl);
        if (cUrl.isEmpty() || aUrl.isEmpty() || !aUrl.equals(cUrl)) return false;

        String aRt = normalizeRuntime(aMode, activeRuntime);
        String cRt = cleanText(clipRuntime).toLowerCase(Locale.ROOT);
        if (aRt.isEmpty()) return false;

        if (!aRt.equals(cRt)) return false;

        String cInst = cleanText(clipInstanceId);
        String aInst = cleanText(activeInstanceId);
        return !cInst.isEmpty() && cInst.equals(aInst);
    }

    static int drainQueueInDir(
            File queueDir,
            String activeMode,
            String activeUrl,
            String activeRuntime,
            String activeInstanceId,
            String activeTargetId,
            String credentialId,
            ClipUploader uploader
    ) throws Exception {
        String normalizedMode = normalizeMode(activeMode);
        String normalizedUrl = normalizeUrl(activeUrl);
        String normalizedRuntime = normalizeRuntime(normalizedMode, activeRuntime);
        String normalizedInstance = cleanText(activeInstanceId);
        if (queueDir == null || normalizedUrl.isEmpty() || normalizedRuntime.isEmpty()
                || cleanText(activeTargetId).isEmpty() || cleanText(credentialId).isEmpty()) {
            return 0;
        }
        File[] files = RecordingQueue.listClipsOldestFirst(queueDir);
        int uploaded = 0;
        for (File file : files) {
            String[] parts = file.getName().split("-", 2);
            if (parts.length != 2 || parts[1].length() <= 4) continue;
            String id = parts[1].substring(0, parts[1].length() - 4);
            long at;
            try {
                at = Long.parseLong(parts[0]);
            } catch (NumberFormatException e) {
                continue;
            }
            File metaFile = new File(queueDir, at + "-" + id + ".json");
            if (!metaFile.isFile()) {
                // Skip legacy unbound clips so target switches never cross-write them.
                continue;
            }
            boolean flush;
            String clipMode;
            String clipUrl;
            String clipTargetId;
            String clipRuntime;
            String clipInstanceId;
            try {
                String raw = new String(Files.readAllBytes(metaFile.toPath()), StandardCharsets.UTF_8);
                Map<String, Object> meta = TargetPrefsStore.parseJsonObject(raw);
                flush = Boolean.TRUE.equals(meta.get("recording_flush"));
                clipMode = stringField(meta, "target_mode");
                clipUrl = normalizeUrl(stringField(meta, "target_url"));
                clipTargetId = cleanText(stringField(meta, "target_id"));
                if (!activeTargetId.equals(clipTargetId) || !credentialId.equals(stringField(meta, "credential_id"))
                        || !id.equals(stringField(meta, "id"))) continue;
                clipRuntime = stringField(meta, "target_runtime");
                clipInstanceId = stringField(meta, "target_instance_id");
            } catch (Exception e) {
                continue;
            }
            if (!matchesQueuedTarget(
                    clipMode, clipUrl, clipRuntime, clipInstanceId,
                    normalizedMode, normalizedUrl, normalizedRuntime, normalizedInstance
            )) {
                continue;
            }
            String effectiveRuntime = normalizeRuntime(clipMode, clipRuntime);
            uploader.upload(file, metaFile, id, at, clipTargetId, clipMode, effectiveRuntime, clipUrl, clipInstanceId, flush);
            uploaded++;
        }
        return uploaded;
    }

    private void drainQueueForTarget(
            String activeMode,
            String activeUrl,
            String authToken,
            String activeTargetId,
            String activeRuntime,
            String activeInstanceId
    ) {
        String normalizedMode = normalizeMode(activeMode);
        String normalizedUrl = normalizeUrl(activeUrl);
        String normalizedRuntime = normalizeRuntime(normalizedMode, activeRuntime);
        String normalizedInstance = cleanText(activeInstanceId);
        if (normalizedUrl.isEmpty() || normalizedRuntime.isEmpty()) return;
        boolean changed = false;
        try {
            String credentialId = SecureTokenStore.credentialId(authToken);
            int count = drainQueueInDir(
                    queueDir,
                    normalizedMode,
                    normalizedUrl,
                    normalizedRuntime,
                    normalizedInstance,
                    activeTargetId,
                    credentialId,
                    (pcmFile, metaFile, id, at, clipTargetId, clipMode, clipRuntime, clipUrl, clipInstanceId, flush) -> {
                        if (released) throw new IOException("录音服务已停止");
                        boolean hasAudio = pcmFile.length() > 0;
                        RecordingQueue.deliver(pcmFile, metaFile, pcm ->
                                RecordingEndpoint.upload(flush, pcm, id, at, clipUrl, clipInstanceId, credentialId,
                                        () -> tokenSource.current(clipTargetId, clipMode, clipRuntime, clipUrl, clipInstanceId)));
                        if (hasAudio) clipsUploaded.incrementAndGet();
                        synchronized (lock) {
                            if (STATE_RECORDING.equals(state)) lastError = "";
                        }
                    }
            );
            if (count > 0) {
                changed = true;
            }
        } catch (Exception e) {
            synchronized (lock) {
                if (STATE_RECORDING.equals(state)) {
                    lastError = NativeStrings.get(context, R.string.rec_queued);
                }
            }
            changed = true;
            Log.w(TAG, "queued clip drain failed (" + normalizedMode + "/" + normalizedRuntime + "): " + e.getClass().getSimpleName());
        }
        if (changed) {
            notifyListener();
        }
    }

    private boolean requestAudioFocusLocked() {
        if (audioManager == null) return true;
        AudioAttributes attrs = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                .build();
        focusRequest = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attrs)
                .setOnAudioFocusChangeListener(focusListener)
                .setAcceptsDelayedFocusGain(true)
                .build();
        int res = audioManager.requestAudioFocus(focusRequest);
        return res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED;
    }

    private void abandonAudioFocusLocked() {
        if (audioManager == null || focusRequest == null) return;
        try {
            audioManager.abandonAudioFocusRequest(focusRequest);
        } catch (Throwable ignored) {
        }
        focusRequest = null;
    }

    private void notifyListener() {
        if (listener != null) {
            listener.onStateChanged(snapshot());
        }
    }

    private static String normalizeMode(String value) {
        return "local".equals(value) ? "local" : "remote";
    }

    private static String normalizeRuntime(String mode, String value) {
        if ("remote".equals(normalizeMode(mode))) {
            return "remote";
        }
        String rt = cleanText(value).toLowerCase(Locale.ROOT);
        // Never reinterpret unsupported or missing clip metadata as a Rust recording.
        if ("rust".equals(rt)) {
            return rt;
        }
        return "";
    }

    private static String cleanText(String value) {
        return value == null ? "" : value.trim();
    }

    private static String stringField(Map<String, Object> map, String key) {
        Object val = map.get(key);
        return val instanceof String ? (String) val : "";
    }

    private static String normalizeUrl(String value) {
        return value == null ? "" : value.trim().replaceAll("/+$", "");
    }
}
