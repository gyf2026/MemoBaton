package org.memobaton.android;

import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Embedded Tailscale (tsnet) bridge for Android local-host Serve/Funnel.
 * Runs in userspace without root or occupying Android's system VPN slot.
 * Go runtime classes live inside {@link GoRuntimeHolder} so libgojni.so is
 * never loaded until Serve/Funnel is actually started.
 */
public final class TailscaleBridge {
    private static final String TAG = "MemoBatonTailscale";
    public static final String TAILSCALE_PACKAGE = "com.tailscale.ipn";
    public static final String TAILSCALE_DOWNLOAD_URL = "https://tailscale.com/download/android";

    public static final String PREF_TAILSCALE_MODE = "tailscale_mode";
    public static final String PREF_TAILSCALE_URL = "tailscale_url";
    public static final String PREF_TAILSCALE_AUTH_URL = "tailscale_auth_url";
    public static final String PREF_TAILSCALE_STATE = "tailscale_state";
    public static final String PREF_TAILSCALE_ERROR = "tailscale_error";
    public static final String PREF_TAILSCALE_PROMPT_URL = "tailscale_prompt_url";

    public static final String STATE_OFF = "off";
    public static final String STATE_STARTING = "starting";
    public static final String STATE_NEEDS_LOGIN = "needs_login";
    public static final String STATE_RUNNING = "running";
    public static final String STATE_ERROR = "error";

    private static volatile Context sAppContext;
    private static volatile String sAuthUrl = "";
    private static final AtomicBoolean sGoInitialized = new AtomicBoolean(false);
    private static final AtomicBoolean sStarted = new AtomicBoolean(false);
    private static ConnectivityManager.NetworkCallback sNetworkCallback;
    private static final Handler sMain = new Handler(Looper.getMainLooper());

    /**
     * Isolates references to go.Seq and Memophintsnet so ART only loads libgojni.so
     * when the tailscale_tunnel plugin actually starts Serve or Funnel.
     */
    private static final class GoRuntimeHolder {
        static void setContext(Context app) {
            go.Seq.setContext(app);
        }

        static String start(String stateDir, String hostname, String target, String mode, int port) throws Exception {
            if (diagnosticsEnabled()) {
                return org.memophin.tsnet.memophintsnet.Memophintsnet.startDiagnostic(stateDir, hostname, target, mode, port);
            }
            return org.memophin.tsnet.memophintsnet.Memophintsnet.start(stateDir, hostname, target, mode, port);
        }

        static String diagnostic() {
            return org.memophin.tsnet.memophintsnet.Memophintsnet.startupDiagnosticJSON();
        }

        static String stop() {
            return org.memophin.tsnet.memophintsnet.Memophintsnet.stop();
        }

        static String statusJSON() {
            return org.memophin.tsnet.memophintsnet.Memophintsnet.statusJSON();
        }

        static void notifyNetworkChanged() {
            org.memophin.tsnet.memophintsnet.Memophintsnet.notifyNetworkChanged();
        }
    }

    private TailscaleBridge() {}

    static boolean diagnosticsEnabled() {
        return BuildConfig.DEBUG && "isolated".equals(BuildConfig.BUILD_TYPE);
    }

    // A dump must never initialize the Go runtime or start a tunnel.
    static String startupDiagnostic() {
        if (!diagnosticsEnabled() || !isRuntimeLoaded()) return "null";
        return GoRuntimeHolder.diagnostic();
    }

    /** Pure context binding; never loads Go runtime or libgojni.so. */
    public static void bindContext(Context context) {
        if (context == null) return;
        sAppContext = context.getApplicationContext();
    }

    /** Alias kept for callers; strictly lazy and never initializes go.Seq. */
    public static void init(Context context) {
        bindContext(context);
    }

    public static boolean isRuntimeLoaded() {
        return sGoInitialized.get();
    }

    private static synchronized void ensureGoInitialized() {
        if (sGoInitialized.get()) return;
        Context app = sAppContext;
        if (app == null) {
            throw new IllegalStateException("TailscaleBridge context not bound");
        }
        GoRuntimeHolder.setContext(app);
        sGoInitialized.set(true);
    }

    private static synchronized void registerNetworkCallbackLocked() {
        if (sNetworkCallback != null) return;
        Context ctx = sAppContext;
        if (ctx == null) return;
        try {
            ConnectivityManager cm = (ConnectivityManager) ctx.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm == null) return;
            ConnectivityManager.NetworkCallback cb = new ConnectivityManager.NetworkCallback() {
                @Override
                public void onAvailable(Network network) {
                    notifyNetworkChanged();
                }

                @Override
                public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) {
                    notifyNetworkChanged();
                }

                @Override
                public void onLost(Network network) {
                    notifyNetworkChanged();
                }
            };
            cm.registerDefaultNetworkCallback(cb);
            sNetworkCallback = cb;
        } catch (Throwable e) {
            Log.w(TAG, "registerNetworkCallback failed", e);
        }
    }

    private static synchronized void unregisterNetworkCallbackLocked() {
        ConnectivityManager.NetworkCallback cb = sNetworkCallback;
        sNetworkCallback = null;
        if (cb == null) return;
        Context ctx = sAppContext;
        if (ctx == null) return;
        try {
            ConnectivityManager cm = (ConnectivityManager) ctx.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm != null) {
                cm.unregisterNetworkCallback(cb);
            }
        } catch (Throwable ignored) {
        }
    }

    public static boolean isTailscaleAppInstalled(Context ctx) {
        Context target = ctx != null ? ctx : sAppContext;
        if (target == null) return false;
        try {
            PackageManager pm = target.getPackageManager();
            if (Build.VERSION.SDK_INT >= 33) {
                pm.getPackageInfo(TAILSCALE_PACKAGE, PackageManager.PackageInfoFlags.of(0));
            } else {
                pm.getPackageInfo(TAILSCALE_PACKAGE, 0);
            }
            return true;
        } catch (Throwable ignored) {
            return false;
        }
    }

    public static String savedMode(Context ctx) {
        SharedPreferences p = prefs(ctx);
        if (p == null) return STATE_OFF;
        String m = p.getString(PREF_TAILSCALE_MODE, STATE_OFF);
        return ("serve".equals(m) || "funnel".equals(m)) ? m : STATE_OFF;
    }

    public static String liveUrl(Context ctx) {
        SharedPreferences p = prefs(ctx);
        if (p == null) return "";
        String url = p.getString(PREF_TAILSCALE_URL, "");
        return url == null ? "" : url.trim();
    }

    private static SharedPreferences prefs(Context ctx) {
        Context target = ctx != null ? ctx : sAppContext;
        return target == null ? null : MemoBatonHostService.openPrefs(target);
    }

    private static String stateDir() {
        Context ctx = sAppContext;
        if (ctx == null) return "";
        File preferred = new File(ctx.getFilesDir(), "memobaton-core/tsnet-state");
        File legacy = new File(ctx.getFilesDir(), "memophin-core/tsnet-state");
        File dir = preferred.exists() ? preferred : (legacy.exists() ? legacy : preferred);
        if (!dir.isDirectory()) {
            //noinspection ResultOfMethodCallIgnored
            dir.mkdirs();
        }
        return dir.getAbsolutePath();
    }

    static final class Hostname {
        static String fromModel(String device) {
            String model = device == null ? "" : device.toLowerCase(Locale.ROOT);
            StringBuilder sb = new StringBuilder("memobaton-");
            boolean prevDash = false;
            for (int i = 0; i < model.length() && sb.length() < 28; i++) {
                char c = model.charAt(i);
                if ((c >= 'a' && c <= 'z') || (c >= '0' && c <= '9')) {
                    sb.append(c);
                    prevDash = false;
                } else if (!prevDash && sb.length() > 10) {
                    sb.append('-');
                    prevDash = true;
                }
            }
            String host = sb.toString().replaceAll("-+$", "");
            if ("memobaton".equals(host) || host.isEmpty()) host = "memobaton-phone";
            return "isolated".equals(BuildConfig.BUILD_TYPE) ? host + "-isolated" : host;
        }
    }

    public static String enable(String rawMode, int localPort) {
        String mode = rawMode == null ? "" : rawMode.trim().toLowerCase(Locale.ROOT);
        if (!"serve".equals(mode) && !"funnel".equals(mode)) {
            throw new IllegalArgumentException("Unsupported tailscale mode: " + rawMode);
        }
        Context ctx = sAppContext;
        if (ctx == null) {
            throw new IllegalStateException("TailscaleBridge not initialized");
        }
        SharedPreferences p = prefs(ctx);
        if (p != null) {
            p.edit()
                    .putString(PREF_TAILSCALE_MODE, mode)
                    .putString(PREF_TAILSCALE_STATE, STATE_STARTING)
                    .putString(PREF_TAILSCALE_ERROR, "")
                    .apply();
        }
        sAuthUrl = "";
        sStarted.set(true);
        String target = "http://127.0.0.1:" + localPort;
        String raw;
        try {
            ensureGoInitialized();
            registerNetworkCallbackLocked();
            raw = GoRuntimeHolder.start(stateDir(), Hostname.fromModel(Build.MODEL), target, mode, 443);
        } catch (Throwable e) {
            String msg = e.getMessage() == null ? e.toString() : e.getMessage();
            Log.e(TAG, "Memophintsnet.start failed");
            sStarted.set(false);
            unregisterNetworkCallbackLocked();
            if (p != null) {
                p.edit()
                        .putString(PREF_TAILSCALE_STATE, STATE_ERROR)
                        .putString(PREF_TAILSCALE_ERROR, "runtime_error")
                        .apply();
            }
            return errorJson(mode, msg);
        }
        JSONObject obj = enrichAndPersist(raw);
        return obj.toString();
    }

    public static String disable() {
        Context ctx = sAppContext;
        SharedPreferences p = prefs(ctx);
        if (!sGoInitialized.get()) {
            if (p != null) {
                p.edit()
                        .putString(PREF_TAILSCALE_MODE, STATE_OFF)
                        .putString(PREF_TAILSCALE_STATE, STATE_OFF)
                        .putString(PREF_TAILSCALE_URL, "")
                        .putString(PREF_TAILSCALE_AUTH_URL, "")
                        .putString(PREF_TAILSCALE_PROMPT_URL, "")
                        .putString(PREF_TAILSCALE_ERROR, "")
                        .apply();
            }
            sAuthUrl = "";
            sStarted.set(false);
            unregisterNetworkCallbackLocked();
            return idleJson(STATE_OFF, "");
        }
        String raw;
        try {
            raw = GoRuntimeHolder.stop();
        } catch (Throwable e) {
            String msg = e.getMessage() == null ? e.toString() : e.getMessage();
            Log.e(TAG, "Memophintsnet.stop failed");
            if (p != null) {
                p.edit()
                        .putString(PREF_TAILSCALE_STATE, STATE_ERROR)
                        .putString(PREF_TAILSCALE_ERROR, "runtime_error")
                        .apply();
            }
            try {
                JSONObject obj = new JSONObject(idleJson(STATE_OFF, msg));
                obj.put("running", true);
                obj.put("stop_failed", true);
                obj.put("phase", STATE_ERROR);
                obj.put("mode", savedMode(ctx));
                obj.put("desired_mode", STATE_OFF);
                obj.put("https_ready", false);
                obj.put("error", msg);
                return obj.toString();
            } catch (Exception jsonErr) {
                return errorJson(STATE_OFF, msg);
            }
        }
        if (p != null) {
            p.edit()
                    .putString(PREF_TAILSCALE_MODE, STATE_OFF)
                    .putString(PREF_TAILSCALE_STATE, STATE_OFF)
                    .putString(PREF_TAILSCALE_URL, "")
                    .putString(PREF_TAILSCALE_AUTH_URL, "")
                    .putString(PREF_TAILSCALE_PROMPT_URL, "")
                    .putString(PREF_TAILSCALE_ERROR, "")
                    .apply();
        }
        sAuthUrl = "";
        sStarted.set(false);
        unregisterNetworkCallbackLocked();
        JSONObject obj = enrichAndPersist(raw);
        return obj.toString();
    }

    public static void stopRuntimeOnly() {
        sStarted.set(false);
        unregisterNetworkCallbackLocked();
        if (!sGoInitialized.get()) return;
        try {
            GoRuntimeHolder.stop();
        } catch (Throwable e) {
            Log.w(TAG, "stopRuntimeOnly failed", e);
        }
    }

    static String loginUrl() {
        return sAuthUrl;
    }

    public static void clearStalePrefState(Context ctx) {
        sAuthUrl = "";
        SharedPreferences p = prefs(ctx);
        if (p != null) {
            p.edit()
                    .putString(PREF_TAILSCALE_STATE, STATE_OFF)
                    .putString(PREF_TAILSCALE_URL, "")
                    .putString(PREF_TAILSCALE_AUTH_URL, "")
                    .putString(PREF_TAILSCALE_PROMPT_URL, "")
                    .putString(PREF_TAILSCALE_ERROR, "")
                    .apply();
        }
    }

    /**
     * Stops the embedded tunnel first (throwing if stop fails), then removes persisted
     * tsnet state under memobaton-core/tsnet-state (and legacy memophin-core/tsnet-state) and clears Tailscale preferences.
     */
    public static String resetState() {
        String disableRaw = disable();
        JSONObject disableObj;
        try {
            disableObj = (disableRaw == null || disableRaw.trim().isEmpty())
                    ? new JSONObject()
                    : new JSONObject(disableRaw);
        } catch (Exception e) {
            disableObj = new JSONObject();
        }
        String errText = disableObj.optString("error", "").trim();
        boolean stopFailed = disableObj.optBoolean("stop_failed", false)
                || disableObj.optBoolean("running", false)
                || errText.startsWith("stop_failed");
        if (stopFailed) {
            throw new IllegalStateException(errText.isEmpty() ? "停止内置 Tailscale 隧道失败" : errText);
        }

        Context ctx = sAppContext;
        long removedBytes = 0L;
        String removedDir = "";
        if (ctx != null) {
            File dir = new File(ctx.getFilesDir(), "memobaton-core/tsnet-state");
            if (dir.exists()) {
                removedBytes += directorySize(dir);
                deleteRecursively(dir);
                removedDir = dir.getAbsolutePath();
            }
            File legacyDir = new File(ctx.getFilesDir(), "memophin-core/tsnet-state");
            if (legacyDir.exists()) {
                removedBytes += directorySize(legacyDir);
                deleteRecursively(legacyDir);
                if (removedDir.isEmpty()) removedDir = legacyDir.getAbsolutePath();
            }
            SharedPreferences p = prefs(ctx);
            if (p != null) {
                p.edit()
                        .remove(PREF_TAILSCALE_MODE)
                        .remove(HostNetwork.PREF_SAVED_TAILSCALE_MODE)
                        .remove(PREF_TAILSCALE_URL)
                        .remove(PREF_TAILSCALE_AUTH_URL)
                        .remove(PREF_TAILSCALE_STATE)
                        .remove(PREF_TAILSCALE_ERROR)
                        .remove(PREF_TAILSCALE_PROMPT_URL)
                        .commit();
            }
        }
        sAuthUrl = "";
        try {
            JSONObject out = new JSONObject();
            out.put("ok", true);
            out.put("reset", true);
            out.put("removed_dir", removedDir);
            out.put("removed_bytes", removedBytes);
            return out.toString();
        } catch (Exception e) {
            return "{\"ok\":true,\"reset\":true}";
        }
    }

    private static long directorySize(File target) {
        if (target == null || !target.exists()) return 0L;
        if (target.isFile()) return Math.max(0L, target.length());
        long total = 0L;
        File[] children = target.listFiles();
        if (children != null) {
            for (File child : children) {
                total += directorySize(child);
            }
        }
        return total;
    }

    private static void deleteRecursively(File target) {
        if (target == null || !target.exists()) return;
        File[] children = target.listFiles();
        if (children != null) {
            for (File child : children) {
                deleteRecursively(child);
            }
        }
        //noinspection ResultOfMethodCallIgnored
        target.delete();
    }

    public static String statusJson() {
        if (!sStarted.get() || !sGoInitialized.get()) {
            return idleJson(savedMode(sAppContext), "");
        }
        try {
            String raw = GoRuntimeHolder.statusJSON();
            return enrichAndPersist(raw).toString();
        } catch (Throwable e) {
            Log.w(TAG, "statusJSON failed");
            sAuthUrl = "";
            SharedPreferences p = prefs(sAppContext);
            if (p != null) p.edit().putString(PREF_TAILSCALE_STATE, STATE_ERROR)
                    .putString(PREF_TAILSCALE_URL, "").apply();
            return errorJson(savedMode(sAppContext), "status_unavailable");
        }
    }

    public static void notifyNetworkChanged() {
        MemoBatonHostService.wakeLocalCenters();
        if (!sStarted.get() || !sGoInitialized.get()) return;
        try {
            GoRuntimeHolder.notifyNetworkChanged();
        } catch (Throwable e) {
            Log.w(TAG, "notifyNetworkChanged failed", e);
        }
    }

    private static JSONObject enrichAndPersist(String raw) {
        JSONObject obj;
        try {
            obj = (raw == null || raw.trim().isEmpty()) ? new JSONObject() : new JSONObject(raw);
        } catch (Exception e) {
            obj = new JSONObject();
        }
        Context ctx = sAppContext;
        boolean appInstalled = isTailscaleAppInstalled(ctx);
        try {
            obj.put("installed", true);
            obj.put("embedded", true);
            obj.put("runtime_loaded", sGoInitialized.get());
            obj.put("tailscale_app_installed", appInstalled);
            if (!obj.has("phase") || obj.isNull("phase") || obj.optString("phase", "").trim().isEmpty()) {
                obj.put("phase", STATE_OFF);
            }
            if (!obj.has("https_ready")) {
                obj.put("https_ready", false);
            }
            if (!obj.has("cert_error")) {
                obj.put("cert_error", "");
            }
            if (!obj.has("free_ports")) {
                JSONArray ports = new JSONArray();
                ports.put(443);
                ports.put(8443);
                ports.put(10000);
                obj.put("free_ports", ports);
            }
        } catch (Exception ignored) {
        }

        boolean needsLogin = obj.optBoolean("needs_login", false);
        boolean running = obj.optBoolean("running", false);
        boolean httpsReady = obj.optBoolean("https_ready", false);
        String authUrl = obj.optString("auth_url", "").trim();
        String liveMode = obj.optString("mode", STATE_OFF);
        String desiredMode = obj.optString("desired_mode", STATE_OFF);
        String url = obj.isNull("url") ? "" : obj.optString("url", "").trim();
        String err = obj.optString("error", "").trim();
        String certErr = obj.optString("cert_error", "").trim();
        String phase = obj.optString("phase", STATE_OFF).trim();
        String backendState = obj.optString("backend_state", "Stopped");

        String uiState;
        if (STATE_ERROR.equals(phase)
                || (!certErr.isEmpty() && !httpsReady && STATE_ERROR.equals(phase))
                || (!err.isEmpty() && !needsLogin && STATE_OFF.equals(liveMode) && !"provisioning_https".equals(phase))) {
            uiState = STATE_ERROR;
        } else if (needsLogin || STATE_NEEDS_LOGIN.equals(phase) || (!authUrl.isEmpty() && STATE_OFF.equals(liveMode))) {
            uiState = STATE_NEEDS_LOGIN;
        } else if (running && httpsReady && ("serve".equals(liveMode) || "funnel".equals(liveMode))) {
            uiState = STATE_RUNNING;
        } else if ("connecting".equals(phase)
                || "starting_tunnel".equals(phase)
                || "provisioning_https".equals(phase)
                || "Starting".equals(backendState)
                || !STATE_OFF.equals(desiredMode)) {
            uiState = STATE_STARTING;
        } else {
            uiState = STATE_OFF;
        }

        if (STATE_RUNNING.equals(uiState) && !liveMode.equals(savedMode(ctx))) uiState = STATE_ERROR;
        boolean persistUrl = ("serve".equals(liveMode) || "funnel".equals(liveMode)) && running && httpsReady;
        // This is a one-use authorization link. Neither WebView nor disk needs a copy.
        sAuthUrl = STATE_NEEDS_LOGIN.equals(uiState) ? HostNetwork.safeHttps(authUrl, true) : "";
        SharedPreferences p = prefs(ctx);
        if (p != null) {
            SharedPreferences.Editor ed = p.edit()
                    .putString(PREF_TAILSCALE_STATE, uiState)
                    .putString(PREF_TAILSCALE_URL, (STATE_RUNNING.equals(uiState) && persistUrl) ? url : "")
                    .putString(PREF_TAILSCALE_ERROR, err.isEmpty() ? "" : "runtime_error");
            if (STATE_RUNNING.equals(uiState)) {
                ed.putString(PREF_TAILSCALE_PROMPT_URL, "");
            }
            ed.apply();
        }

        return obj;
    }

    private static String idleJson(String desiredMode, String error) {
        try {
            JSONObject obj = new JSONObject();
            obj.put("installed", true);
            obj.put("embedded", true);
            obj.put("runtime_loaded", sGoInitialized.get());
            obj.put("running", false);
            obj.put("backend_state", "Stopped");
            obj.put("phase", (error != null && !error.isEmpty()) ? STATE_ERROR : STATE_OFF);
            obj.put("https_ready", false);
            obj.put("cert_error", "");
            obj.put("needs_login", false);
            obj.put("auth_url", "");
            obj.put("dns_name", JSONObject.NULL);
            obj.put("mode", STATE_OFF);
            obj.put("desired_mode", desiredMode == null ? STATE_OFF : desiredMode);
            obj.put("url", JSONObject.NULL);
            obj.put("funnel_allowed", true);
            obj.put("port", JSONObject.NULL);
            JSONArray ports = new JSONArray();
            ports.put(443);
            ports.put(8443);
            ports.put(10000);
            obj.put("free_ports", ports);
            obj.put("error", error == null ? "" : error);
            obj.put("tailscale_app_installed", isTailscaleAppInstalled(sAppContext));
            return obj.toString();
        } catch (Exception e) {
            return "{\"installed\":true,\"embedded\":true,\"running\":false,\"phase\":\"off\",\"https_ready\":false,\"cert_error\":\"\",\"mode\":\"off\"}";
        }
    }

    private static String errorJson(String desiredMode, String message) {
        try {
            JSONObject obj = new JSONObject(idleJson(desiredMode, message));
            obj.put("phase", STATE_ERROR);
            obj.put("https_ready", false);
            obj.put("cert_error", "");
            return obj.toString();
        } catch (Exception e) {
            return idleJson(desiredMode, message);
        }
    }

    static void openExternalUrl(Context ctx, String url) {
        if (ctx == null || url == null || url.trim().isEmpty()) return;
        sMain.post(() -> {
            try {
                if (!url.equals(sAuthUrl)) return;
                Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse(url.trim()));
                i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                ctx.startActivity(i);
            } catch (Throwable e) {
                Log.w(TAG, "failed to open Tailscale authorization");
            }
        });
    }

}
