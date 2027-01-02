package org.memobaton.android;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.content.res.AssetManager;
import android.os.BatteryManager;
import android.os.Build;
import android.os.IBinder;
import android.os.PowerManager;
import android.util.Log;
import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.net.HttpURLConnection;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Enumeration;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

public final class MemoBatonHostService extends Service {
    public static final String ACTION_START = "org.memobaton.android.action.HOST_START";
    public static final String ACTION_STOP = "org.memobaton.android.action.HOST_STOP";
    public static final String ACTION_STOP_HOST = "org.memobaton.android.action.HOST_STOP_ONLY";
    public static final String ACTION_RECORD_START = "org.memobaton.android.action.RECORD_START";
    public static final String ACTION_RECORD_PAUSE = "org.memobaton.android.action.RECORD_PAUSE";
    public static final String ACTION_RECORD_RESUME = "org.memobaton.android.action.RECORD_RESUME";
    public static final String ACTION_RECORD_STOP = "org.memobaton.android.action.RECORD_STOP";
    public static final String ACTION_DRAIN_QUEUE = "org.memobaton.android.action.DRAIN_QUEUE";

    public static final String PREFS = "memobaton";
    public static final String LEGACY_PREFS = "memophin";
    public static final String STATE = "host_service_state";
    public static final String PREF_MODE = "mode";
    public static final String RUNTIME_RUST = "rust";
    public static final String RUST_SERVER_LIB_NAME = "libmemobaton_rust_server.so";
    public static final String SHERPA_C_API_LIB_NAME = "libsherpa-onnx-c-api.so";
    public static final String RUST_DATA_SUBDIR = "memobaton-rust-core";
    public static final String LEGACY_RUST_DATA_SUBDIR = "memophin-rust-core";
    public static final String PREF_REMOTE_URL = "backend_url";
    public static final String PREF_LOOPBACK_URL = "loopback_url";
    public static final String PREF_TOKEN = "recording_token";
    public static final String PREF_RUST_LOCAL_CONSOLE_TOKEN = "rust_local_console_token";
    public static final String PREF_RUST_LOCAL_RECORDING_TOKEN = "rust_local_recording_token";
    public static final String PREF_RUST_INSTANCE_ID = "rust_instance_id";
    public static final String PREF_ACTIVE_TARGET_ID = "active_target_id";
    public static final String PREF_ACTIVE_INSTANCE_ID = "active_instance_id";
    public static final String PREF_EXTERNAL_ACCESS = "external_access";
    public static final String PREF_ADVERTISED_URLS = "advertised_urls";
    public static final String PREF_LOW_POWER = "low_power";
    public static final String PREF_BATTERY_PCT = "battery_pct";
    public static final String PREF_RECORDING_STATE = "recording_state";
    public static final String PREF_RECORDING_CLIPS = "recording_clips";
    public static final String PREF_RECORDING_QUEUED = "recording_queued";
    public static final String PREF_RECORDING_EVICTED = "recording_evicted";
    public static final String PREF_RECORDING_DISK_EVICTED = "recording_disk_evicted";
    public static final String PREF_RECORDING_ERROR = "recording_error";
    public static final String PREF_MODEL_DOWNLOAD_STATUS = "model_download_status";

    public static final int CORE_PORT = BuildConfig.CORE_PORT;
    public static final String LOOPBACK_URL = "http://127.0.0.1:" + CORE_PORT;
    private static final String DEFAULT_SPEAKER_MODEL_URL =
            "https://hf-mirror.com/csukuangfj/speaker-embedding-models/resolve/main/"
                    + NativeAudioRuntime.DEFAULT_SPEAKER_FILENAME;
    private static final String[] ASR_MODEL_FILES = {
            "encoder.onnx", "decoder.onnx", "joiner.onnx", "tokens.txt"
    };

    private static final String TAG = "MemoBatonHost";
    static final String CHANNEL = "memobaton_host";
    static final int HOST_NOTIFICATION_ID = 4101;
    static final int AUDIO_NOTIFICATION_ID = 4103;
    private static final int LOW_BATTERY_THRESHOLD_PCT = 15;
    private static final String WEB_ASSET_ROOT = "web";
    private static final String RUST_WEB_DEST_SUBDIR = RUST_DATA_SUBDIR + "/web";
    private static final String WEB_MARKER_NAME = ".memobaton-web-version";

    private final java.util.concurrent.ScheduledExecutorService lifecycle = Executors.newSingleThreadScheduledExecutor(r -> {
        Thread t = new Thread(r, "memobaton-host-lifecycle");
        t.setDaemon(true);
        return t;
    });
    private final ExecutorService downloader = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "memobaton-model-downloader");
        t.setDaemon(true);
        return t;
    });
    private final AtomicInteger generation = new AtomicInteger(0);
    private volatile boolean destroyed;
    private static volatile boolean sCoreRunning;
    private static volatile String sActiveCoreRuntime = "none";
    private static volatile boolean sRustRequireTokenEnabled;
    private static volatile String sLastHostError = "";
    private static volatile String sLiveRecordingState = ContinuousRecorder.STATE_IDLE;
    private static volatile boolean sRecorderSessionActive;
    private static volatile MemoBatonHostService sActiveService;
    private volatile boolean coreRunning;
    private volatile Process rustProcess;
    private volatile LocalHostControlServer controlServer;
    private volatile HostNetwork network;

    static String networkCommand(String action, String instance) {
        MemoBatonHostService host = sActiveService;
        if (host == null || host.network == null || host.destroyed) return "{}";
        return host.network.command(action, instance);
    }

    /** Best-effort non-blocking wake for multi-center reconnect on host network changes. */
    static void wakeLocalCenters() {
        MemoBatonHostService host = sActiveService;
        if (host == null || !host.localRustAlive()) return;
        final String token = host.prefs.getString(PREF_RUST_LOCAL_CONSOLE_TOKEN, "");
        if (token == null || token.trim().isEmpty()) return;
        host.downloader.execute(() -> {
            HttpURLConnection conn = null;
            try {
                conn = (HttpURLConnection) new URL(LOOPBACK_URL + "/api/admin/centers/wake").openConnection();
                conn.setRequestMethod("POST");
                conn.setConnectTimeout(2000);
                conn.setReadTimeout(2000);
                conn.setDoOutput(true);
                conn.setRequestProperty("Authorization", "Bearer " + token);
                conn.setRequestProperty("X-MemoBaton-Admin", "1");
                conn.setRequestProperty("Content-Type", "application/json");
                try (java.io.OutputStream out = conn.getOutputStream()) {
                    out.write("{}".getBytes(StandardCharsets.UTF_8));
                }
                conn.getResponseCode();
            } catch (Throwable ignored) {
                // Best-effort wakeup; background backoff handles offline states.
            } finally {
                if (conn != null) conn.disconnect();
            }
        });
    }

    boolean localRustAlive() {
        Process proc = rustProcess;
        return !destroyed && coreRunning && proc != null && proc.isAlive();
    }

    void stopExposedCore() {
        stopCoreQuietly();
        hostState = "stopped";
        prefs.edit().putString(STATE, hostState).apply();
        updateNotification();
    }

    boolean rebindNetwork() {
        if (destroyed || !"local".equals(prefs.getString(PREF_MODE, ""))) return false;
        hostState = "starting";
        startOrRebindRustCore(generation.get());
        return localRustAlive();
    }

    private Thread rustLogThread;

    static SharedPreferences openPrefs(Context ctx) {
        SharedPreferences current = ctx.getSharedPreferences(PREFS, MODE_PRIVATE);
        if (!current.getAll().isEmpty()) {
            return current;
        }
        SharedPreferences legacy = ctx.getSharedPreferences(LEGACY_PREFS, MODE_PRIVATE);
        java.util.Map<String, ?> legacyAll = legacy.getAll();
        if (legacyAll == null || legacyAll.isEmpty()) {
            return current;
        }
        SharedPreferences.Editor ed = current.edit();
        for (java.util.Map.Entry<String, ?> entry : legacyAll.entrySet()) {
            String key = entry.getKey();
            Object val = entry.getValue();
            if (key == null || val == null || PREF_TOKEN.equals(key)) continue;
            if (val instanceof String) ed.putString(key, (String) val);
            else if (val instanceof Boolean) ed.putBoolean(key, (Boolean) val);
            else if (val instanceof Integer) ed.putInt(key, (Integer) val);
            else if (val instanceof Long) ed.putLong(key, (Long) val);
            else if (val instanceof Float) ed.putFloat(key, (Float) val);
            else if (val instanceof Set<?>) {
                Set<String> copy = new LinkedHashSet<>();
                for (Object item : (Set<?>) val) {
                    if (item instanceof String) copy.add((String) item);
                }
                ed.putStringSet(key, copy);
            }
        }
        ed.apply();
        return current;
    }

    public static File resolveRustDataDir(Context ctx) {
        File filesDir = ctx.getFilesDir();
        File preferred = new File(filesDir, RUST_DATA_SUBDIR);
        if (preferred.exists()) {
            return preferred;
        }
        File legacy = new File(filesDir, LEGACY_RUST_DATA_SUBDIR);
        if (legacy.isDirectory()) {
            return legacy;
        }
        return preferred;
    }

    static boolean triggerQueueDrainNow(Context ctx) {
        if (ctx == null) return false;
        if ("remote".equals(openPrefs(ctx).getString(PREF_MODE, "")) && !isRecorderSessionActive()) {
            return RecordingRetryJob.retryNow(ctx);
        }
        MemoBatonHostService activeSvc = sActiveService;
        if (activeSvc != null && activeSvc.recorder != null) {
            TargetPrefsStore.TargetDescriptor target = activeSvc.resolveActiveTargetDescriptor();
            if (!target.baseUrl.isEmpty()) {
                activeSvc.recorder.triggerDrain(
                        target.mode,
                        target.baseUrl,
                        activeSvc.recordingTokenForTarget(target),
                        target.id,
                        target.runtime,
                        target.instanceId
                );
                return true;
            }
            return false;
        }
        if ("remote".equals(openPrefs(ctx).getString(PREF_MODE, ""))) return false;
        Intent intent = new Intent(ctx, MemoBatonHostService.class).setAction(ACTION_DRAIN_QUEUE);
        try {
            ctx.startService(intent);
            return true;
        } catch (Throwable e) {
            Log.w(TAG, "triggerQueueDrainNow startService failed", e);
            return false;
        }
    }

    public static boolean isCoreRunning() {
        return sCoreRunning;
    }

    public static String activeCoreRuntime() {
        return sActiveCoreRuntime;
    }

    public static String lastHostError() {
        return sLastHostError;
    }

    public static File rustServerBinaryFile(Context ctx) {
        String nativeDir = ctx.getApplicationInfo().nativeLibraryDir;
        if (nativeDir == null || nativeDir.isEmpty()) {
            return new File(RUST_SERVER_LIB_NAME);
        }
        return new File(nativeDir, RUST_SERVER_LIB_NAME);
    }

    public static boolean isRustServerAvailable(Context ctx) {
        try {
            File bin = rustServerBinaryFile(ctx);
            return bin.isFile() && bin.length() > 0;
        } catch (Throwable e) {
            return false;
        }
    }

    public static boolean isRustRequireTokenEnabled() {
        return sRustRequireTokenEnabled;
    }

    public static String getRustLocalConsoleToken(Context ctx) {
        if (ctx == null) return "";
        try {
            return SecureTokenStore.get(ctx).getInternal(PREF_RUST_LOCAL_CONSOLE_TOKEN);
        } catch (Throwable e) {
            return "";
        }
    }

    public static String getRustLocalRecordingToken(Context ctx) {
        if (ctx == null) return "";
        try {
            return SecureTokenStore.get(ctx).getInternal(PREF_RUST_LOCAL_RECORDING_TOKEN);
        } catch (Throwable e) {
            return "";
        }
    }

    public static void clearRustLocalConsoleToken(Context ctx) {
        if (ctx == null) return;
        try {
            SecureTokenStore.get(ctx).removeInternal(PREF_RUST_LOCAL_CONSOLE_TOKEN);
        } catch (Throwable ignored) {
        }
    }

    public static void clearRustLocalRecordingToken(Context ctx) {
        if (ctx == null) return;
        try {
            SecureTokenStore.get(ctx).removeInternal(PREF_RUST_LOCAL_RECORDING_TOKEN);
        } catch (Throwable ignored) {
        }
    }

    public static String getRustInstanceId(Context ctx) {
        if (ctx == null) return "";
        SharedPreferences p = openPrefs(ctx);
        String id = p.getString(PREF_RUST_INSTANCE_ID, "");
        return id == null ? "" : id.trim();
    }

    static boolean isAuthReadyForExternalAccess(
            String runtime,
            boolean running,
            boolean requireTokenEnabled,
            String consoleToken,
            String instanceId
    ) {
        if (consoleToken == null || consoleToken.trim().isEmpty()) {
            return false;
        }
        return RUNTIME_RUST.equals(runtime) && instanceId != null && !instanceId.trim().isEmpty()
                && (!running || requireTokenEnabled);
    }

    public static boolean isLocalAuthReady(Context ctx, String desiredRuntime) {
        if (ctx == null) return false;
        return isAuthReadyForExternalAccess(
                desiredRuntime,
                sCoreRunning && RUNTIME_RUST.equals(sActiveCoreRuntime),
                sRustRequireTokenEnabled,
                getRustLocalConsoleToken(ctx),
                getRustInstanceId(ctx)
        );
    }

    public static String liveRecordingState() {
        return sLiveRecordingState;
    }

    static boolean hasActiveService() {
        return sActiveService != null;
    }

    static ContinuousRecorder.Snapshot activeRecording() {
        MemoBatonHostService service = sActiveService;
        if (service == null || service.recorder == null || !service.recorder.isSessionActive()) return null;
        return service.recorder.snapshot();
    }

    static boolean recordingSilenced() {
        MemoBatonHostService service = sActiveService;
        return service != null && service.recorder != null && service.recorder.isSilenced();
    }

    static long recordingElapsedMs() {
        MemoBatonHostService service = sActiveService;
        return service == null || service.recorder == null ? 0 : service.recorder.elapsedMs();
    }

    static boolean canStartCore(String mode, String action) {
        return "local".equals(mode) && ACTION_START.equals(action);
    }

    public static boolean isRecorderSessionActive() {
        return sRecorderSessionActive;
    }
    private volatile boolean lowPowerActive;
    private volatile int lastBatteryPct = -1;
    private volatile String hostState = "stopped";
    private int foregroundId;
    private volatile boolean micForegroundActive;

    private ContinuousRecorder recorder;
    private BroadcastReceiver powerReceiver;
    private SharedPreferences prefs;

    @Override
    public void onCreate() {
        super.onCreate();
        clearOrphanNotifications(this);
        sActiveService = this;
        prefs = openPrefs(this);
        TailscaleBridge.bindContext(getApplicationContext());
        network = new HostNetwork(this, prefs, lifecycle);
        createChannel(this);
        SecureTokenStore.get(this).quarantineLegacyToken(prefs);
        SecureTokenStore.get(this).quarantineLegacyToken(getSharedPreferences(LEGACY_PREFS, MODE_PRIVATE));
        recorder = new ContinuousRecorder(this, this::onRecorderStateChanged, this::currentRecordingToken);
        // Reset any stale recording state left behind by a killed/restarted process.
        sLiveRecordingState = ContinuousRecorder.STATE_IDLE;
        sRecorderSessionActive = false;
        prefs.edit()
                .putString(PREF_RECORDING_STATE, ContinuousRecorder.STATE_IDLE)
                .putInt(PREF_RECORDING_QUEUED, ContinuousRecorder.countQueuedClips(getFilesDir()))
                .putString(PREF_RECORDING_ERROR, "")
                .apply();
        registerPowerReceiver();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? ACTION_START : intent.getAction();
        if (action == null) action = ACTION_START;

        // Android may restart a killed microphone service with a null intent.
        // Never start an idle Core or reopen the microphone in remote mode.
        if (ACTION_START.equals(action) && !canStartCore(prefs.getString(PREF_MODE, ""), action)) {
            // Promote with explicit foregroundServiceType on API 34+ before stopSelf() to avoid
            // SecurityException / ForegroundServiceDidNotStartInTimeException during mode-switch race.
            promoteForeground(micForegroundActive && isRecorderSessionActive());
            if (!isRecorderSessionActive()) stopSelf(startId);
            return START_NOT_STICKY;
        }

        if (ACTION_STOP.equals(action)) {
            if (recorder != null) {
                recorder.stop();
            }
            stopSelf();
            return START_NOT_STICKY;
        }

        if (ACTION_STOP_HOST.equals(action)) {
            generation.incrementAndGet();
            lifecycle.execute(() -> {
                network.close();
                network.resetRestoreFlag();
                stopCoreQuietly();
                hostState = "stopped";
                sLastHostError = "";
                prefs.edit().putString(STATE, hostState).apply();
                updateNotification();
                if (recorder == null || !recorder.isSessionActive()) {
                    stopSelf(startId);
                }
            });
            return START_NOT_STICKY;
        }

        boolean wantsMic = ACTION_RECORD_START.equals(action) || ACTION_RECORD_RESUME.equals(action);
        promoteForeground(wantsMic || (micForegroundActive && isRecorderSessionActive()));

        destroyed = false;
        switch (action) {
            case ACTION_START:
                hostState = "starting";
                prefs.edit().putString(STATE, hostState).apply();
                updateNotification();
                final int gen = generation.incrementAndGet();
                lifecycle.execute(() -> startOrRebindCore(gen));
                break;

            case ACTION_RECORD_START:
                if (!hasRecordAudioPermission()) {
                    sLiveRecordingState = ContinuousRecorder.STATE_ERROR;
                    sRecorderSessionActive = false;
                    persistRecorderSnapshot(new ContinuousRecorder.Snapshot(
                            ContinuousRecorder.STATE_ERROR, 0,
                            ContinuousRecorder.countQueuedClips(getFilesDir()),
                            NativeStrings.get(this, R.string.mic_missing), "", ""));
                    promoteForeground(false);
                    break;
                }
                startOrResumeRecording(false);
                break;

            case ACTION_RECORD_PAUSE:
                if (recorder != null && recorder.isSessionActive()) {
                    recorder.pause();
                } else {
                    sLiveRecordingState = ContinuousRecorder.STATE_IDLE;
                    sRecorderSessionActive = false;
                    persistRecorderSnapshot(new ContinuousRecorder.Snapshot(
                            ContinuousRecorder.STATE_IDLE,
                            prefs.getInt(PREF_RECORDING_CLIPS, 0),
                            ContinuousRecorder.countQueuedClips(getFilesDir()),
                            "", "", ""));
                }
                promoteForeground(false);
                updateNotification();
                break;

            case ACTION_RECORD_RESUME:
                if (!hasRecordAudioPermission()) {
                    sLiveRecordingState = ContinuousRecorder.STATE_ERROR;
                    sRecorderSessionActive = false;
                    persistRecorderSnapshot(new ContinuousRecorder.Snapshot(
                            ContinuousRecorder.STATE_ERROR,
                            prefs.getInt(PREF_RECORDING_CLIPS, 0),
                            ContinuousRecorder.countQueuedClips(getFilesDir()),
                            NativeStrings.get(this, R.string.mic_missing), "", ""));
                    promoteForeground(false);
                    break;
                }
                startOrResumeRecording(true);
                break;

            case ACTION_RECORD_STOP:
                if (recorder != null) {
                    recorder.stop(true);
                }
                sLiveRecordingState = ContinuousRecorder.STATE_IDLE;
                sRecorderSessionActive = false;
                persistRecorderSnapshot(new ContinuousRecorder.Snapshot(
                        ContinuousRecorder.STATE_IDLE,
                        recorder == null ? prefs.getInt(PREF_RECORDING_CLIPS, 0) : recorder.snapshot().clipsUploaded,
                        ContinuousRecorder.countQueuedClips(getFilesDir()),
                        "", "", ""));
                promoteForeground(false);
                updateNotification();
                if (!coreRunning && !"starting".equals(hostState)) {
                    // Do not cancel the remote tail in onDestroy. A later start
                    // supersedes this stop, and an outage falls back to the job.
                    if (recorder == null) {
                        stopSelf(startId);
                    } else {
                        android.os.Handler main = new android.os.Handler(getMainLooper());
                        Runnable finish = () -> {
                            if (!destroyed && !coreRunning && !isRecorderSessionActive()) stopSelf(startId);
                        };
                        main.postDelayed(finish, 30000);
                        recorder.afterUploads(() -> {
                            main.removeCallbacks(finish);
                            main.post(finish);
                        });
                    }
                    return START_NOT_STICKY;
                }
                break;

            case ACTION_DRAIN_QUEUE: {
                TargetPrefsStore.TargetDescriptor active = resolveActiveTargetDescriptor();
                if (recorder != null && !active.baseUrl.isEmpty()) {
                    recorder.triggerDrain(
                            active.mode,
                            active.baseUrl,
                            recordingTokenForTarget(active),
                            active.id,
                            active.runtime,
                            active.instanceId
                    );
                }
                if (!coreRunning && !"starting".equals(hostState) && (recorder == null || !recorder.isSessionActive())) {
                    stopSelf();
                    return START_NOT_STICKY;
                }
                break;
            }

            case ACTION_STOP:
            default:
                if (!isRecorderSessionActive() && !coreRunning) stopSelf(startId);
                return START_NOT_STICKY;
        }
        return START_STICKY;
    }

    private synchronized void promoteForeground(boolean withMicrophone) {
        boolean useMic = withMicrophone && hasRecordAudioPermission();
        int id = useMic ? AUDIO_NOTIFICATION_ID : HOST_NOTIFICATION_ID;
        Notification notif = buildNotification(id);
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                int type = ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC;
                if (useMic && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    type |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
                }
                startForeground(id, notif, type);
            } else {
                startForeground(id, notif);
            }
            micForegroundActive = useMic;
        } catch (SecurityException e) {
            Log.w(TAG, "microphone FGS promotion rejected, falling back to dataSync", e);
            micForegroundActive = false;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(id, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
            } else {
                startForeground(id, notif);
            }
        }
        if (foregroundId == AUDIO_NOTIFICATION_ID && id == HOST_NOTIFICATION_ID) {
            getSystemService(NotificationManager.class).cancel(AUDIO_NOTIFICATION_ID);
        }
        foregroundId = id;
        updateSecondaryNotification();
    }

    private boolean hasRecordAudioPermission() {
        return checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
    }

    private TargetPrefsStore.TargetDescriptor resolveActiveTargetDescriptor() {
        String configJson = TargetPrefsStore.load(this);
        TargetPrefsStore.TargetDescriptor fromStore = TargetPrefsStore.findActiveTarget(configJson);
        if (fromStore != null) {
            if ("local".equals(fromStore.mode)) {
                return new TargetPrefsStore.TargetDescriptor(
                        fromStore.id, "local", RUNTIME_RUST, LOOPBACK_URL, getRustInstanceId(this));
            }
            return fromStore;
        }
        String mode = normalizeMode(prefs.getString(PREF_MODE, "remote"));
        String targetId = prefs.getString(PREF_ACTIVE_TARGET_ID, "");
        if ("local".equals(mode)) {
            return new TargetPrefsStore.TargetDescriptor(
                    targetId == null ? "" : targetId.trim(),
                    "local",
                    RUNTIME_RUST,
                    LOOPBACK_URL,
                    getRustInstanceId(this)
            );
        }
        String url = prefs.getString(PREF_REMOTE_URL, "").trim().replaceAll("/+$", "");
        String inst = prefs.getString(PREF_ACTIVE_INSTANCE_ID, "");
        return new TargetPrefsStore.TargetDescriptor(
                targetId == null ? "" : targetId.trim(),
                "remote",
                "remote",
                url,
                inst == null ? "" : inst.trim()
        );
    }

    private String recordingTokenForTarget(TargetPrefsStore.TargetDescriptor target) {
        return recordingTokenForTarget(this, target);
    }

    static String recordingTokenForTarget(Context context, TargetPrefsStore.TargetDescriptor target) {
        if (target == null) return "";
        if ("local".equals(target.mode)) {
            if (RUNTIME_RUST.equals(target.runtime)) {
                return getRustLocalRecordingToken(context);
            }
            return "";
        }
        return SecureTokenStore.get(context).getRemote(target);
    }

    private String currentRecordingToken(String id, String mode, String runtime, String url, String instance) {
        TargetPrefsStore.TargetDescriptor active = resolveActiveTargetDescriptor();
        if (!active.id.equals(id) || !ContinuousRecorder.matchesQueuedTarget(mode, url, runtime, instance,
                active.mode, active.baseUrl, active.runtime, active.instanceId)) return "";
        String original = recordingTokenForTarget(active);
        // A slow Keystore read can overlap a target change, just like a retry job.
        TargetPrefsStore.TargetDescriptor current = resolveActiveTargetDescriptor();
        return current.id.equals(id) && ContinuousRecorder.matchesQueuedTarget(mode, url, runtime, instance,
                current.mode, current.baseUrl, current.runtime, current.instanceId) ? original : "";
    }

    private void startOrResumeRecording(boolean allowResume) {
        TargetPrefsStore.TargetDescriptor target = resolveActiveTargetDescriptor();
        String token = recordingTokenForTarget(target);
        if (allowResume) {
            recorder.resumeOrStart(target.mode, target.baseUrl, token, target.id, target.runtime, target.instanceId);
        } else {
            recorder.start(target.mode, target.baseUrl, token, target.id, target.runtime, target.instanceId);
        }
        // Keep the capture identity immutable. Revocation must not silently
        // re-pair an existing session under a newly minted credential.
        updateNotification();
    }

    private void onRecorderStateChanged(ContinuousRecorder.Snapshot snap) {
        sLiveRecordingState = snap.state;
        sRecorderSessionActive = recorder != null && recorder.isSessionActive();
        persistRecorderSnapshot(snap);
        updateNotification();
        if (ContinuousRecorder.STATE_ERROR.equals(snap.state) && !sRecorderSessionActive) {
            new android.os.Handler(getMainLooper()).post(() -> {
                if (destroyed || isRecorderSessionActive() || foregroundId != AUDIO_NOTIFICATION_ID) return;
                if (coreRunning || "starting".equals(hostState)) promoteForeground(false);
                else stopSelf();
            });
        }
    }

    private void persistRecorderSnapshot(ContinuousRecorder.Snapshot snap) {
        prefs.edit()
                .putString(PREF_RECORDING_STATE, snap.state)
                .putInt(PREF_RECORDING_CLIPS, snap.clipsUploaded)
                .putInt(PREF_RECORDING_QUEUED, snap.clipsQueued)
                .putInt(PREF_RECORDING_EVICTED, recorder == null ? 0 : recorder.getEvictedClips())
                .putInt(PREF_RECORDING_DISK_EVICTED, recorder == null ? 0 : recorder.getDiskEvictions())
                .putString(PREF_RECORDING_ERROR, snap.lastError)
                .apply();
    }

    private void startOrRebindCore(int gen) {
        if (!"local".equals(prefs.getString(PREF_MODE, ""))) return;
        startOrRebindRustCore(gen);
    }

    private void startOrRebindRustCore(int gen) {
        try {
            if (destroyed || gen != generation.get()) return;
            File rustBin = rustServerBinaryFile(this);
            if (!rustBin.isFile() || rustBin.length() <= 0) {
                stopCoreQuietly();
                hostState = "missing_rust_binary";
                sLastHostError = NativeStrings.get(this, R.string.core_missing, RUST_SERVER_LIB_NAME);
                prefs.edit().putString(STATE, hostState).apply();
                updateNotification();
                if (recorder == null || !recorder.isSessionActive()) {
                    stopSelf();
                }
                return;
            }
            // Stop any previously running Core instance before rebinding the Core port.
            stopCoreQuietly();
            if (destroyed || gen != generation.get()) return;

            File dataDir = resolveRustDataDir(this);
            if (!dataDir.isDirectory() && !dataDir.mkdirs()) {
                throw new IOException("failed to create rust data dir: " + dataDir);
            }
            // Always ensure local Rust auth pairing BEFORE spawning the server.
            JSONObject pairing = ensureLocalRustPairingTokens(this);
            String consoleToken = getRustLocalConsoleToken(this);
            String recordingToken = getRustLocalRecordingToken(this);
            String instanceId = getRustInstanceId(this);
            if (!pairing.optBoolean("ready", false)
                    || consoleToken.isEmpty()
                    || recordingToken.isEmpty()
                    || instanceId.isEmpty()) {
                hostState = "error";
                sRustRequireTokenEnabled = false;
                sLastHostError = NativeStrings.get(this, R.string.auth_failed);
                prefs.edit()
                        .putBoolean(PREF_EXTERNAL_ACCESS, false)
                        .putString(STATE, hostState)
                        .apply();
                persistAdvertisedUrls(false, Collections.emptyList());
                updateNotification();
                if (recorder == null || !recorder.isSessionActive()) {
                    stopSelf();
                }
                return;
            }

            String nativeDir = getApplicationInfo().nativeLibraryDir;
            String rustWebDir = extractUiAssets(WEB_ASSET_ROOT, RUST_WEB_DEST_SUBDIR);
            String mobileDir = extractUiAssets("mobile", RUST_DATA_SUBDIR + "/mobile");
            String modelDir = NativeAudioRuntime.defaultModelDir(getFilesDir());
            String speakerModelPath = NativeAudioRuntime.defaultSpeakerModelPath(getFilesDir());
            String sherpaLibPath = new File(nativeDir, SHERPA_C_API_LIB_NAME).getAbsolutePath();
            network.verifyInstance(instanceId);
            List<String> advertisedIps = network.lanIps();
            boolean allowExternal = !advertisedIps.isEmpty();
            if (allowExternal && !isAuthReadyForExternalAccess(RUNTIME_RUST, false, true, consoleToken, instanceId)) {
                allowExternal = false;
                prefs.edit().putBoolean(PREF_EXTERNAL_ACCESS, false).apply();
                sLastHostError = NativeStrings.get(this, R.string.auth_gate);
            }
            String bindHost = allowExternal ? "0.0.0.0" : "127.0.0.1";
            prefs.edit().putBoolean(PREF_EXTERNAL_ACCESS, allowExternal).apply();
            persistAdvertisedUrls(allowExternal, advertisedIps);
            StringBuilder advertisedCsv = new StringBuilder();
            if (allowExternal) {
                for (String ip : advertisedIps) {
                    if (advertisedCsv.length() > 0) advertisedCsv.append(',');
                    advertisedCsv.append("http://").append(ip).append(':').append(CORE_PORT);
                }
            }

            List<String> cmd = new ArrayList<>();
            cmd.add(rustBin.getAbsolutePath());
            cmd.add("--data-dir");
            cmd.add(dataDir.getAbsolutePath());
            cmd.add("--host");
            cmd.add(bindHost);
            cmd.add("--port");
            cmd.add(String.valueOf(CORE_PORT));
            cmd.add("--require-token");
            cmd.add("--web-dir");
            cmd.add(rustWebDir);
            cmd.add("--mobile-dir");
            cmd.add(mobileDir);

            ProcessBuilder pb = new ProcessBuilder(cmd);
            pb.directory(dataDir);
            pb.redirectErrorStream(true);
            String existingLd = pb.environment().get("LD_LIBRARY_PATH");
            String ldPath = (existingLd == null || existingLd.isEmpty())
                    ? nativeDir
                    : nativeDir + ":" + existingLd;
            pb.environment().put("LD_LIBRARY_PATH", ldPath);
            pb.environment().put("MEMOBATON_DATA_DIR", dataDir.getAbsolutePath());
            pb.environment().put("MEMOBATON_ASR_MODEL_DIR", modelDir);
            pb.environment().put("MEMOBATON_SHERPA_LIB_PATH", sherpaLibPath);
            pb.environment().put("MEMOBATON_SPEAKER_MODEL_PATH", speakerModelPath);
            stopControlServerQuietly();
            try {
                LocalHostControlServer ctrl = new LocalHostControlServer(
                        new File(dataDir, ".android-control-token"),
                        new LocalHostControlServer.Delegate() {
                            @Override
                            public LocalHostControlServer.StatusSnapshot readStatus() {
                                boolean active = (recorder != null && recorder.isReceivingAudio())
                                        || ContinuousRecorder.STATE_RECORDING.equals(sLiveRecordingState);
                                int pending = ContinuousRecorder.countQueuedClips(getFilesDir());
                                return new LocalHostControlServer.StatusSnapshot(active, sLiveRecordingState, pending);
                            }

                            @Override
                            public LocalHostControlServer.ControlResult handleRecordAction(String action) {
                                if ("start".equals(action)) {
                                    if (!hasRecordAudioPermission()) {
                                        return LocalHostControlServer.ControlResult.error(
                                                412, "mic_permission_missing", "Microphone permission required");
                                    }
                                    // Resume when paused, or start fresh when idle, via existing resumeOrStart().
                                    dispatchLocalRecordAction(ACTION_RECORD_RESUME);
                                    return LocalHostControlServer.ControlResult.ok(action);
                                }
                                if ("pause".equals(action)) {
                                    dispatchLocalRecordAction(ACTION_RECORD_PAUSE);
                                    return LocalHostControlServer.ControlResult.ok(action);
                                }
                                if ("stop".equals(action)) {
                                    dispatchLocalRecordAction(ACTION_RECORD_STOP);
                                    return LocalHostControlServer.ControlResult.ok(action);
                                }
                                return LocalHostControlServer.ControlResult.error(
                                        400, "invalid_action", "Unsupported action");
                            }
                        });
                controlServer = ctrl;
                pb.environment().put("MEMOBATON_CAPTURE_CONTROL_URL", ctrl.baseUrl());
                pb.environment().put("MEMOBATON_CAPTURE_CONTROL_TOKEN_FILE", ctrl.tokenFile().getAbsolutePath());
                pb.environment().remove("MEMOBATON_DESKTOP_CONTROL_URL");
                pb.environment().remove("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE");
            } catch (IOException e) {
                Log.w(TAG, "local host control server failed to start", e);
                pb.environment().remove("MEMOBATON_CAPTURE_CONTROL_URL");
                pb.environment().remove("MEMOBATON_CAPTURE_CONTROL_TOKEN_FILE");
                pb.environment().remove("MEMOBATON_DESKTOP_CONTROL_URL");
                pb.environment().remove("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE");
            }
            String tsnetUrl = network.registeredUrl();
            String tsnetMode = tsnetUrl.isEmpty() ? "off" : network.registeredMode();
            boolean tsnetActive = ("serve".equals(tsnetMode) || "funnel".equals(tsnetMode))
                    && !tsnetUrl.isEmpty()
                    && isAuthReadyForExternalAccess(RUNTIME_RUST, false, true, consoleToken, instanceId);
            pb.environment().put("MEMOBATON_EXTERNAL_ACCESS", (allowExternal || tsnetActive) ? "true" : "false");
            if (tsnetActive) {
                pb.environment().put("MEMOBATON_TSNET_MODE", tsnetMode);
                pb.environment().put("MEMOBATON_TSNET_URL", tsnetUrl);
            } else {
                pb.environment().remove("MEMOBATON_TSNET_MODE");
                pb.environment().remove("MEMOBATON_TSNET_URL");
            }
            if (!tsnetUrl.isEmpty()) {
                if (advertisedCsv.length() > 0) advertisedCsv.append(',');
                advertisedCsv.append(tsnetUrl);
            }
            if (advertisedCsv.length() > 0) {
                pb.environment().put("MEMOBATON_ADVERTISED_URLS", advertisedCsv.toString());
            } else {
                pb.environment().remove("MEMOBATON_ADVERTISED_URLS");
            }

            Log.i(TAG, "starting memo core: " + rustBin.getAbsolutePath()
                    + " host=" + bindHost + " port=" + CORE_PORT
                    + " requireToken=true external=" + allowExternal
                    + " webDir=" + rustWebDir
                    + " modelDir=" + modelDir);
            Process proc = pb.start();
            rustProcess = proc;
            rustLogThread = new Thread(() -> {
                try (BufferedReader reader = new BufferedReader(
                        new InputStreamReader(proc.getInputStream(), StandardCharsets.UTF_8))) {
                    String line;
                    while ((line = reader.readLine()) != null) {
                        Log.i(TAG, "memo-core: " + SecureTokenStore.redactTokens(line));
                    }
                } catch (IOException ignored) {
                }
                // Reuse the log reader to observe an unexpected exit without polling.
                try {
                    int code = proc.waitFor();
                    if (!destroyed && rustProcess == proc) {
                        lifecycle.execute(() -> onRustExit(proc, gen, code));
                    }
                } catch (InterruptedException interrupted) {
                    Thread.currentThread().interrupt();
                } catch (java.util.concurrent.RejectedExecutionException shuttingDown) {
                    // Service teardown owns cleanup.
                }
            }, "memobaton-memo-core-log");
            rustLogThread.setDaemon(true);
            rustLogThread.start();

            boolean ready = waitForRustHealth(proc, gen, consoleToken);
            if (!ready) {
                boolean alive = proc.isAlive();
                int exitCode = alive ? -999 : proc.exitValue();
                stopRustProcessQuietly();
                if (destroyed || gen != generation.get()) return;
                throw new IOException(alive
                        ? NativeStrings.get(this, R.string.core_timeout)
                        : NativeStrings.get(this, R.string.core_exit, exitCode));
            }
            if (destroyed || gen != generation.get()) {
                stopRustProcessQuietly();
                return;
            }

            coreRunning = true;
            sCoreRunning = true;
            sActiveCoreRuntime = RUNTIME_RUST;
            sRustRequireTokenEnabled = true;
            sLastHostError = "";
            hostState = "core-runtime-ready";
            prefs.edit().putString(STATE, hostState).apply();
            if (lowPowerActive) {
                sendRustLowPower(true);
            }
            TargetPrefsStore.TargetDescriptor active = resolveActiveTargetDescriptor();
            if (recorder != null && "local".equals(active.mode) && RUNTIME_RUST.equals(active.runtime)
                    && ContinuousRecorder.countQueuedClips(getFilesDir()) > 0) {
                recorder.triggerDrain("local", LOOPBACK_URL, recordingToken, active.id, RUNTIME_RUST, instanceId);
            }
            updateNotification();
            network.restoreSavedExposures();
        } catch (Throwable e) {
            stopRustProcessQuietly();
            coreRunning = false;
            sCoreRunning = false;
            sActiveCoreRuntime = "none";
            sRustRequireTokenEnabled = false;
            hostState = "error";
            sLastHostError = e.getMessage() != null && !e.getMessage().trim().isEmpty()
                    ? SecureTokenStore.redactTokens(e.getMessage().trim())
                    : e.getClass().getSimpleName();
            Log.e(TAG, "memo core failed to start: " + sLastHostError);
            if (!destroyed && gen == generation.get() && network.rollbackFailedExposure()) {
                startOrRebindRustCore(gen);
                return;
            }
            prefs.edit().putString(STATE, hostState).apply();
            updateNotification();
            if (recorder == null || !recorder.isSessionActive()) {
                stopSelf();
            }
        }
    }

    private void onRustExit(Process proc, int gen, int code) {
        // A stopped or replaced process must never tear down its successor.
        if (destroyed || gen != generation.get() || rustProcess != proc || !coreRunning) return;
        stopCoreQuietly();
        hostState = "error";
        sLastHostError = NativeStrings.get(this, R.string.core_exit, code);
        prefs.edit().putString(STATE, hostState).apply();
        updateNotification();
        network.close();
        if (!isRecorderSessionActive() && gen == generation.get()) stopSelf();
    }

    private boolean waitForRustHealth(Process proc, int gen, String consoleToken) {
        long deadline = System.currentTimeMillis() + 12000L;
        while (System.currentTimeMillis() < deadline) {
            if (destroyed || gen != generation.get()) return false;
            if (!proc.isAlive()) return false;
            HttpURLConnection conn = null;
            try {
                if (!getRustInstanceId(this).equals(RecordingEndpoint.instance(LOOPBACK_URL))) return false;
                conn = (HttpURLConnection) new URL(LOOPBACK_URL + "/api/status").openConnection(java.net.Proxy.NO_PROXY);
                conn.setInstanceFollowRedirects(false);
                conn.setConnectTimeout(500);
                conn.setReadTimeout(800);
                if (consoleToken != null && !consoleToken.isEmpty()) {
                    conn.setRequestProperty("Authorization", "Bearer " + consoleToken);
                }
                int code = conn.getResponseCode();
                if (code == 200) {
                    return true;
                }
            } catch (IOException ignored) {
            } finally {
                if (conn != null) conn.disconnect();
            }
            try {
                Thread.sleep(200L);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return false;
            }
        }
        return false;
    }

    private void sendRustLowPower(boolean enabled) {
        HttpURLConnection conn = null;
        try {
            String consoleToken = getRustLocalConsoleToken(this);
            if (consoleToken.isEmpty() || !getRustInstanceId(this).equals(RecordingEndpoint.instance(LOOPBACK_URL))) return;
            conn = (HttpURLConnection) new URL(LOOPBACK_URL + "/api/core/low_power").openConnection(java.net.Proxy.NO_PROXY);
            conn.setInstanceFollowRedirects(false);
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            conn.setConnectTimeout(1500);
            conn.setReadTimeout(2000);
            conn.setRequestProperty("Content-Type", "application/json");
            conn.setRequestProperty("X-MemoBaton-Admin", "1");
            if (!consoleToken.isEmpty()) {
                conn.setRequestProperty("Authorization", "Bearer " + consoleToken);
            }
            byte[] payload = ("{\"low_power\":" + enabled + "}").getBytes(StandardCharsets.UTF_8);
            try (java.io.OutputStream out = conn.getOutputStream()) {
                out.write(payload);
            }
            conn.getResponseCode();
        } catch (Throwable e) {
            Log.w(TAG, "sendRustLowPower failed", e);
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private void stopRustProcessQuietly() {
        Process proc = rustProcess;
        rustProcess = null;
        if (proc != null) {
            try {
                proc.destroy();
                if (!proc.waitFor(2, TimeUnit.SECONDS)) {
                    proc.destroyForcibly();
                    proc.waitFor(1, TimeUnit.SECONDS);
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                proc.destroyForcibly();
            } catch (Throwable ignored) {
            }
        }
        Thread logT = rustLogThread;
        rustLogThread = null;
        if (logT != null) {
            logT.interrupt();
        }
    }

    public static synchronized JSONObject ensureLocalRustPairingTokens(Context ctx) {
        if (ctx == null) return new JSONObject();
        File rustBin = rustServerBinaryFile(ctx);
        if (!rustBin.isFile() || rustBin.length() <= 0) {
            return new JSONObject();
        }
        File dataDir = resolveRustDataDir(ctx);
        if (!dataDir.isDirectory() && !dataDir.mkdirs()) {
            Log.w(TAG, "ensureLocalRustPairingTokens: failed to create rust data dir");
            return new JSONObject();
        }
        String nativeDir = ctx.getApplicationInfo().nativeLibraryDir;
        String existingConsole = getRustLocalConsoleToken(ctx);
        String existingRec = getRustLocalRecordingToken(ctx);

        Process proc = null;
        try {
            List<String> cmd = new ArrayList<>();
            cmd.add(rustBin.getAbsolutePath());
            cmd.add("--data-dir");
            cmd.add(dataDir.getAbsolutePath());
            cmd.add("pair-local");
            cmd.add("--json");

            ProcessBuilder pb = new ProcessBuilder(cmd);
            pb.directory(dataDir);
            String existingLd = pb.environment().get("LD_LIBRARY_PATH");
            String ldPath = (existingLd == null || existingLd.isEmpty())
                    ? nativeDir
                    : nativeDir + ":" + existingLd;
            pb.environment().put("LD_LIBRARY_PATH", ldPath);
            // Pass existing Rust tokens strictly via environment variables (never CLI args).
            pb.environment().put("MEMOBATON_EXISTING_CONSOLE_TOKEN", existingConsole);
            pb.environment().put("MEMOBATON_EXISTING_RECORDING_TOKEN", existingRec);

            proc = pb.start();
            final Process startedProc = proc;
            final StringBuilder stdoutBuf = new StringBuilder();
            Thread stdoutReader = new Thread(() -> {
                try (BufferedReader reader = new BufferedReader(
                        new InputStreamReader(startedProc.getInputStream(), StandardCharsets.UTF_8))) {
                    String line;
                    while ((line = reader.readLine()) != null) {
                        if (stdoutBuf.length() > 0) stdoutBuf.append('\n');
                        stdoutBuf.append(line);
                    }
                } catch (IOException ignored) {
                }
            }, "memobaton-rust-pair-stdout");
            stdoutReader.setDaemon(true);
            stdoutReader.start();

            Thread stderrReader = new Thread(() -> {
                try (BufferedReader reader = new BufferedReader(
                        new InputStreamReader(startedProc.getErrorStream(), StandardCharsets.UTF_8))) {
                    String line;
                    while ((line = reader.readLine()) != null) {
                        Log.w(TAG, "rust-pair: " + SecureTokenStore.redactTokens(line));
                    }
                } catch (IOException ignored) {
                }
            }, "memobaton-rust-pair-stderr");
            stderrReader.setDaemon(true);
            stderrReader.start();

            boolean finished = proc.waitFor(10, TimeUnit.SECONDS);
            if (!finished) {
                proc.destroyForcibly();
                proc.waitFor(1, TimeUnit.SECONDS);
                Log.w(TAG, "ensureLocalRustPairingTokens timed out");
                return new JSONObject();
            }
            stdoutReader.join(1000);
            stderrReader.join(1000);
            int exitCode = proc.exitValue();
            if (exitCode != 0) {
                Log.w(TAG, "ensureLocalRustPairingTokens exited with code=" + exitCode);
                return new JSONObject();
            }

            String jsonLine = "";
            String[] lines = stdoutBuf.toString().split("\\r?\\n");
            for (int i = lines.length - 1; i >= 0; i--) {
                String candidate = lines[i].trim();
                if (!candidate.isEmpty() && candidate.startsWith("{")) {
                    jsonLine = candidate;
                    break;
                }
            }
            if (jsonLine.isEmpty()) {
                Log.w(TAG, "ensureLocalRustPairingTokens returned empty JSON");
                return new JSONObject();
            }

            JSONObject obj = new JSONObject(jsonLine);
            boolean ready = obj.optBoolean("ready", false);
            String instanceId = obj.optString("instance_id", "").trim();
            String consoleTok = obj.optString("console_token", "").trim();
            String recTok = obj.optString("recording_token", "").trim();
            if (!ready || instanceId.isEmpty() || consoleTok.isEmpty() || recTok.isEmpty()) {
                Log.w(TAG, "ensureLocalRustPairingTokens returned incomplete pairing payload");
                return new JSONObject();
            }

            SecureTokenStore store = SecureTokenStore.get(ctx);
            boolean savedConsole = store.putInternal(PREF_RUST_LOCAL_CONSOLE_TOKEN, consoleTok);
            boolean savedRec = store.putInternal(PREF_RUST_LOCAL_RECORDING_TOKEN, recTok);
            if (!savedConsole || !savedRec) {
                Log.w(TAG, "ensureLocalRustPairingTokens failed to persist encrypted tokens");
                return new JSONObject();
            }
            openPrefs(ctx)
                    .edit()
                    .putString(PREF_RUST_INSTANCE_ID, instanceId)
                    .commit();
            return obj;
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            if (proc != null) proc.destroyForcibly();
            return new JSONObject();
        } catch (Throwable e) {
            if (proc != null) proc.destroyForcibly();
            Log.w(TAG, "ensureLocalRustPairingTokens failed (" + e.getClass().getSimpleName() + ")");
            return new JSONObject();
        }
    }

    private void dispatchLocalRecordAction(String action) {
        Intent intent = new Intent(this, MemoBatonHostService.class).setAction(action);
        if ((ACTION_RECORD_START.equals(action) || ACTION_RECORD_RESUME.equals(action))
                && Build.VERSION.SDK_INT >= 26) {
            startForegroundService(intent);
        } else {
            startService(intent);
        }
    }

    private void stopControlServerQuietly() {
        LocalHostControlServer ctrl = controlServer;
        controlServer = null;
        if (ctrl != null) {
            ctrl.close();
        }
    }

    private void stopCoreQuietly() {
        boolean wasRunning = coreRunning;
        coreRunning = false;
        sCoreRunning = false;
        sActiveCoreRuntime = "none";
        sRustRequireTokenEnabled = false;
        if (wasRunning) updateNotification();
        stopControlServerQuietly();
        stopRustProcessQuietly();
        NativeAudioRuntime.release();
    }

    private void registerPowerReceiver() {
        powerReceiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                evaluatePowerState(intent);
            }
        };
        IntentFilter filter = new IntentFilter();
        filter.addAction(Intent.ACTION_BATTERY_CHANGED);
        filter.addAction(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED);
        Intent sticky;
        if (Build.VERSION.SDK_INT >= 33) {
            sticky = registerReceiver(powerReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            sticky = registerReceiver(powerReceiver, filter);
        }
        evaluatePowerState(sticky);
    }

    private void evaluatePowerState(Intent batteryIntent) {
        int pct = lastBatteryPct;
        boolean unplugged = true;
        if (batteryIntent != null && Intent.ACTION_BATTERY_CHANGED.equals(batteryIntent.getAction())) {
            int level = batteryIntent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
            int scale = batteryIntent.getIntExtra(BatteryManager.EXTRA_SCALE, -1);
            int plugged = batteryIntent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0);
            if (level >= 0 && scale > 0) {
                pct = Math.round((level * 100.0f) / scale);
            }
            unplugged = (plugged == 0);
        } else {
            Intent sticky = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
            if (sticky != null) {
                int level = sticky.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
                int scale = sticky.getIntExtra(BatteryManager.EXTRA_SCALE, -1);
                int plugged = sticky.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0);
                if (level >= 0 && scale > 0) {
                    pct = Math.round((level * 100.0f) / scale);
                }
                unplugged = (plugged == 0);
            }
        }
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        boolean powerSave = pm != null && pm.isPowerSaveMode();
        boolean lowPower = (unplugged && pct >= 0 && pct <= LOW_BATTERY_THRESHOLD_PCT) || powerSave;

        boolean changed = (lowPower != lowPowerActive) || (pct != lastBatteryPct);
        lowPowerActive = lowPower;
        lastBatteryPct = pct;
        if (changed) {
            prefs.edit()
                    .putBoolean(PREF_LOW_POWER, lowPower)
                    .putInt(PREF_BATTERY_PCT, pct)
                    .apply();
            final boolean targetLowPower = lowPower;
            lifecycle.execute(() -> {
                if (RUNTIME_RUST.equals(sActiveCoreRuntime) && coreRunning) {
                    sendRustLowPower(targetLowPower);
                }
            });
            updateNotification();
        }
    }

    /**
     * Discovers active non-loopback IPv4 addresses:
     * - wlan* private LAN addresses
     * Tunnels and mobile interfaces are not LAN addresses.
     */
    public static List<String> discoverAdvertisedIps() {
        Set<String> lan = new LinkedHashSet<>();
        try {
            Enumeration<NetworkInterface> interfaces = NetworkInterface.getNetworkInterfaces();
            if (interfaces == null) return Collections.emptyList();
            while (interfaces.hasMoreElements()) {
                NetworkInterface nif = interfaces.nextElement();
                if (!nif.isUp() || nif.isLoopback()) continue;
                String name = nif.getName() == null ? "" : nif.getName().toLowerCase(Locale.ROOT);
                boolean isWlan = name.startsWith("wlan");
                if (!isWlan) continue;
                Enumeration<InetAddress> addrs = nif.getInetAddresses();
                while (addrs.hasMoreElements()) {
                    InetAddress addr = addrs.nextElement();
                    if (!(addr instanceof Inet4Address) || addr.isLoopbackAddress() || addr.isLinkLocalAddress()) {
                        continue;
                    }
                    String host = addr.getHostAddress();
                    if (host == null || host.isEmpty()) continue;
                    if (addr.isSiteLocalAddress()) {
                        lan.add(host);
                    }
                }
            }
        } catch (Throwable e) {
            Log.w(TAG, "failed to enumerate network interfaces", e);
        }
        return new ArrayList<>(lan);
    }

    private void persistAdvertisedUrls(boolean allowExternal, List<String> ips) {
        JSONArray arr = new JSONArray();
        if (allowExternal && ips != null) {
            for (String ip : ips) {
                arr.put("http://" + ip + ":" + CORE_PORT);
            }
        }
        prefs.edit().putString(PREF_ADVERTISED_URLS, arr.toString()).apply();
    }

    static String validateModelDownloadUrl(String rawUrl) throws IOException {
        if (rawUrl == null || rawUrl.trim().isEmpty()) {
            throw new IOException("缺少模型下载地址");
        }
        String trimmed = rawUrl.trim();
        java.net.URI uri;
        try {
            uri = java.net.URI.create(trimmed);
        } catch (IllegalArgumentException e) {
            throw new IOException("模型下载地址无效");
        }
        String scheme = uri.getScheme();
        String host = uri.getHost();
        if (scheme == null || host == null || host.isEmpty() || uri.getUserInfo() != null) {
            throw new IOException("模型下载地址无效");
        }
        String lowerScheme = scheme.toLowerCase(Locale.ROOT);
        String lowerHost = host.toLowerCase(Locale.ROOT);
        boolean isLoopback = "127.0.0.1".equals(lowerHost)
                || "localhost".equals(lowerHost)
                || "::1".equals(lowerHost)
                || "[::1]".equals(lowerHost);
        if (!"https".equals(lowerScheme) && !("http".equals(lowerScheme) && isLoopback)) {
            throw new IOException("模型下载仅允许 HTTPS 或本机回环地址");
        }
        return trimmed;
    }

    static boolean isValidSha256Hex(String value) {
        if (value == null) return false;
        String clean = value.trim().toLowerCase(Locale.ROOT);
        if (clean.length() != 64) return false;
        for (int i = 0; i < clean.length(); i++) {
            char c = clean.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f');
            if (!hex) return false;
        }
        return true;
    }

    static void downloadAtomic(String urlString, File dest, String expectedSha256) throws IOException {
        String safeUrl = validateModelDownloadUrl(urlString);
        if (!isValidSha256Hex(expectedSha256)) {
            throw new IOException("缺少有效 SHA-256 校验值，已拒绝下载");
        }
        String expectedHex = expectedSha256.trim().toLowerCase(Locale.ROOT);
        File parent = dest.getParentFile();
        if (parent != null && !parent.isDirectory() && !parent.mkdirs()) {
            throw new IOException("failed to create dir: " + parent);
        }
        File part = new File(parent, dest.getName() + ".part");
        HttpURLConnection conn = (HttpURLConnection) new URL(safeUrl).openConnection();
        conn.setInstanceFollowRedirects(false);
        conn.setConnectTimeout(15000);
        conn.setReadTimeout(120000);
        try {
            int code = conn.getResponseCode();
            if (code >= 300 && code < 400) {
                throw new IOException("拒绝模型下载重定向 HTTP " + code);
            }
            if (code < 200 || code >= 300) {
                throw new IOException("HTTP " + code + " for " + safeUrl);
            }
            MessageDigest md;
            try {
                md = MessageDigest.getInstance("SHA-256");
            } catch (Exception e) {
                throw new IOException("SHA-256 不可用", e);
            }
            try (InputStream in = conn.getInputStream();
                 FileOutputStream out = new FileOutputStream(part)) {
                byte[] buffer = new byte[16384];
                int read;
                while ((read = in.read(buffer)) >= 0) {
                    if (read > 0) {
                        md.update(buffer, 0, read);
                        out.write(buffer, 0, read);
                    }
                }
                out.getFD().sync();
            }
            if (part.length() <= 0) {
                throw new IOException("empty download for " + dest.getName());
            }
            byte[] digest = md.digest();
            StringBuilder hex = new StringBuilder(digest.length * 2);
            for (byte b : digest) {
                hex.append(String.format(Locale.US, "%02x", b & 0xff));
            }
            if (!expectedHex.equals(hex.toString())) {
                throw new IOException("模型 SHA-256 校验失败: " + dest.getName());
            }
            try {
                Files.move(part.toPath(), dest.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING);
            } catch (IOException atomicUnsupported) {
                Files.move(part.toPath(), dest.toPath(), StandardCopyOption.REPLACE_EXISTING);
            }
        } catch (IOException e) {
            part.delete();
            throw e;
        } finally {
            conn.disconnect();
        }
    }

    private String extractUiAssets(String assetRoot, String destSubdir) throws IOException {
        File webDir = new File(getFilesDir(), destSubdir);
        File marker = new File(webDir, WEB_MARKER_NAME);
        String versionTag = apkVersionTag() + ":" + sha256OfAsset(assetRoot + "/index.html");
        if (marker.isFile() && new File(webDir, "index.html").isFile()) {
            String existing = new String(Files.readAllBytes(marker.toPath()), StandardCharsets.UTF_8).trim();
            if (versionTag.equals(existing)) {
                return webDir.getAbsolutePath();
            }
        }
        deleteRecursively(webDir);
        if (!webDir.mkdirs() && !webDir.isDirectory()) {
            throw new IOException("failed to create web asset dir: " + webDir);
        }
        copyAssetTree(getAssets(), assetRoot, webDir);
        Files.write(marker.toPath(), versionTag.getBytes(StandardCharsets.UTF_8));
        return webDir.getAbsolutePath();
    }

    private String sha256OfAsset(String assetPath) throws IOException {
        try (InputStream in = getAssets().open(assetPath)) {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] buffer = new byte[4096];
            int read;
            while ((read = in.read(buffer)) >= 0) {
                if (read > 0) md.update(buffer, 0, read);
            }
            byte[] digest = md.digest();
            StringBuilder hex = new StringBuilder(digest.length * 2);
            for (byte b : digest) {
                hex.append(String.format(Locale.US, "%02x", b & 0xff));
            }
            return hex.toString();
        } catch (IOException e) {
            throw e;
        } catch (Exception e) {
            throw new IOException("failed to hash asset: " + assetPath, e);
        }
    }

    private String apkVersionTag() {
        try {
            PackageInfo info = getPackageManager().getPackageInfo(getPackageName(), 0);
            long code = Build.VERSION.SDK_INT >= 28 ? info.getLongVersionCode() : info.versionCode;
            return (info.versionName == null ? "unknown" : info.versionName) + ":" + code;
        } catch (Exception e) {
            return "unknown:0";
        }
    }

    private static void copyAssetTree(AssetManager assets, String assetPath, File dest) throws IOException {
        String[] children = assets.list(assetPath);
        if (children == null || children.length == 0) {
            File parent = dest.getParentFile();
            if (parent != null && !parent.isDirectory() && !parent.mkdirs()) {
                throw new IOException("failed to create dir: " + parent);
            }
            try (InputStream in = assets.open(assetPath);
                 FileOutputStream out = new FileOutputStream(dest)) {
                byte[] buffer = new byte[8192];
                int read;
                while ((read = in.read(buffer)) >= 0) {
                    if (read > 0) out.write(buffer, 0, read);
                }
            }
            return;
        }
        if (!dest.isDirectory() && !dest.mkdirs()) {
            throw new IOException("failed to create dir: " + dest);
        }
        for (String child : children) {
            copyAssetTree(assets, assetPath + "/" + child, new File(dest, child));
        }
    }

    private static void deleteRecursively(File target) {
        if (target == null || !target.exists()) return;
        File[] children = target.listFiles();
        if (children != null) {
            for (File child : children) deleteRecursively(child);
        }
        target.delete();
    }

    @Override
    public void onDestroy() {
        if (sActiveService == this) {
            sActiveService = null;
        }
        destroyed = true;
        synchronized (this) {
            if (foregroundId != 0) stopForeground(STOP_FOREGROUND_REMOVE);
            getSystemService(NotificationManager.class).cancel(HOST_NOTIFICATION_ID);
            foregroundId = 0;
        }
        generation.incrementAndGet();

        if (powerReceiver != null) {
            try {
                unregisterReceiver(powerReceiver);
            } catch (IllegalArgumentException ignored) {
            }
            powerReceiver = null;
        }
        if (recorder != null) {
            recorder.release();
        }
        stopControlServerQuietly();
        if ("remote".equals(prefs.getString(PREF_MODE, ""))) RecordingRetryJob.schedule(this);
        sLiveRecordingState = ContinuousRecorder.STATE_IDLE;
        sRecorderSessionActive = false;
        downloader.shutdownNow();
        lifecycle.execute(() -> { network.close(); stopCoreQuietly(); });
        lifecycle.shutdown();
        try {
            if (!lifecycle.awaitTermination(3, TimeUnit.SECONDS)) {
                NativeAudioRuntime.release();
            }
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
            NativeAudioRuntime.release();
        }
        hostState = "stopped";
        prefs.edit().putString(STATE, hostState).apply();
        super.onDestroy();
    }

    @Override
    protected void dump(java.io.FileDescriptor fd, java.io.PrintWriter out, String[] args) {
        if (TailscaleBridge.diagnosticsEnabled() && args != null
                && java.util.Arrays.asList(args).contains("tsnet")) {
            out.println("tsnet_startup=" + TailscaleBridge.startupDiagnostic());
            return;
        }
        super.dump(fd, out, args);
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public void onConfigurationChanged(android.content.res.Configuration config) {
        super.onConfigurationChanged(config);
        createChannel(this);
        updateNotification();
    }

    // A force-killed process may not receive onDestroy for its secondary row.
    static void clearOrphanNotifications(Context context) {
        if (hasActiveService()) return;
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        manager.cancel(HOST_NOTIFICATION_ID);
        manager.cancel(AUDIO_NOTIFICATION_ID);
    }

    static void showVoiceSample(Context context, boolean active) {
        if (isRecorderSessionActive()) return;
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (active) {
            createChannel(context);
            manager.notify(AUDIO_NOTIFICATION_ID, notification(context, R.string.audio_title,
                    NativeStrings.get(context, R.string.voice_sample)));
        } else {
            manager.cancel(AUDIO_NOTIFICATION_ID);
        }
    }

    private static void createChannel(Context context) {
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        String label = NativeStrings.get(context, R.string.channel, NativeStrings.get(context, R.string.app_name));
        manager.createNotificationChannel(new NotificationChannel(CHANNEL, label, NotificationManager.IMPORTANCE_LOW));
    }

    static void refreshNotification() {
        MemoBatonHostService service = sActiveService;
        if (service != null) service.updateNotification();
    }

    private synchronized void updateNotification() {
        // Power callbacks may arrive before promotion or after shutdown.
        if (destroyed || foregroundId == 0) return;
        getSystemService(NotificationManager.class).notify(foregroundId, buildNotification(foregroundId));
        updateSecondaryNotification();
    }

    // Android requires one foreground notification. During microphone use the
    // audio row owns that role, while a live hub keeps its own stable ID.
    private void updateSecondaryNotification() {
        if (foregroundId != AUDIO_NOTIFICATION_ID) return;
        NotificationManager manager = getSystemService(NotificationManager.class);
        if (hubRunning()) manager.notify(HOST_NOTIFICATION_ID, buildNotification(HOST_NOTIFICATION_ID));
        else manager.cancel(HOST_NOTIFICATION_ID);
    }

    private boolean hubRunning() {
        return showRunning(coreRunning, sActiveCoreRuntime, localRustAlive());
    }

    static int recordingText(String state) {
        if (ContinuousRecorder.STATE_PAUSED.equals(state)) return R.string.rec_paused;
        if (ContinuousRecorder.STATE_INTERRUPTED.equals(state)) return R.string.rec_interrupted;
        return 0;
    }

    static boolean showRunning(boolean ready, String runtime, boolean rustAlive) {
        return ready && RUNTIME_RUST.equals(runtime) && rustAlive;
    }

    static int statusTitle(int id, boolean running, boolean receiving) {
        if (id == HOST_NOTIFICATION_ID && running) return R.string.running_title;
        if (id == AUDIO_NOTIFICATION_ID && receiving) return R.string.audio_title;
        return R.string.app_name;
    }

    private Notification buildNotification(int id) {
        boolean running = id == HOST_NOTIFICATION_ID && hubRunning();
        boolean receiving = recorder != null && recorder.isReceivingAudio() && hasRecordAudioPermission();
        int title = statusTitle(id, running, receiving);
        List<String> parts = new ArrayList<>();
        if (running) {
            parts.add(NativeStrings.get(this, R.string.hub_running));
        } else if (id == AUDIO_NOTIFICATION_ID && receiving) {
            parts.add(NativeStrings.get(this, R.string.rec_active));
        } else if (id == HOST_NOTIFICATION_ID && "starting".equals(hostState)) {
            parts.add(NativeStrings.get(this, R.string.hub_starting));
        } else if (id == HOST_NOTIFICATION_ID && "error".equals(hostState)) {
            parts.add(NativeStrings.get(this, R.string.hub_error));
        } else {
            parts.add(NativeStrings.get(this, R.string.background));
        }

        int recording = recordingText(sLiveRecordingState);
        if (recording != 0 && !receiving && (id == AUDIO_NOTIFICATION_ID || !micForegroundActive)) {
            parts.add(NativeStrings.get(this, recording));
        }

        if (running && prefs != null && prefs.getBoolean(PREF_EXTERNAL_ACCESS, false)) {
            parts.add(NativeStrings.get(this, R.string.lan_enabled));
        }
        if (running && prefs != null) {
            String tsState = prefs.getString(TailscaleBridge.PREF_TAILSCALE_STATE, TailscaleBridge.STATE_OFF);
            String tsUrl = TailscaleBridge.liveUrl(this);
            if (TailscaleBridge.STATE_RUNNING.equals(tsState) && !tsUrl.isEmpty()) {
                parts.add(NativeStrings.get(this, R.string.ts_url, tsUrl));
            } else if (TailscaleBridge.STATE_NEEDS_LOGIN.equals(tsState)) {
                parts.add(NativeStrings.get(this, R.string.ts_login));
            }
        }
        if (lowPowerActive) {
            parts.add(NativeStrings.get(this, R.string.low_power));
        }

        return notification(this, title, String.join(" · ", parts));
    }

    private static Notification notification(Context context, int title, String detail) {
        String name = NativeStrings.get(context, R.string.app_name);
        android.app.PendingIntent open = android.app.PendingIntent.getActivity(context, 0,
                new Intent(context, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                android.app.PendingIntent.FLAG_IMMUTABLE | android.app.PendingIntent.FLAG_UPDATE_CURRENT);
        Notification.Builder builder = new Notification.Builder(context, CHANNEL);
        if (Build.VERSION.SDK_INT >= 31) {
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return builder
                .setContentIntent(open)
                .setContentTitle(title == R.string.app_name ? name : NativeStrings.get(context, title, name))
                .setOnlyAlertOnce(true)
                .setContentText(detail)
                .setSmallIcon(R.drawable.ic_stat_memobaton)
                .setOngoing(true)
                .build();
    }

    private static String normalizeMode(String value) {
        return "local".equals(value) ? "local" : "remote";
    }
}
