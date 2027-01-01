package org.memobaton.android;

import android.content.SharedPreferences;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;

import static org.memobaton.android.MemoBatonHostService.*;

/** Exposures belong to this running local host and auto-restore safely when bound to the same instance. */
final class HostNetwork {
    static final String PREF_SAVED_TAILSCALE_MODE = "saved_tailscale_mode";
    static final String PREF_SAVED_LAN_ENABLED = "saved_lan_enabled";
    static final String PREF_SAVED_EXPOSURE_INSTANCE = "saved_exposure_instance";

    private final MemoBatonHostService host;
    private final SharedPreferences prefs;
    private final ScheduledExecutorService lifecycle;
    private volatile String pending = "";
    private volatile String lanError = "";
    private volatile String tunnelError = "";
    private volatile List<String> lanIps = Collections.emptyList();
    private volatile String registeredUrl = "";
    private volatile String registeredMode = "off";
    private volatile String verifiedUrl = "";
    private volatile String funnelVerifiedUrl = "";
    private volatile String funnelFailedUrl = "";
    private volatile String funnelProbeUrl = "";
    private volatile Thread funnelProbeThread = null;
    private static final int MAX_FUNNEL_PROBE_ATTEMPTS = 30;
    private volatile boolean restored = false;
    private String authorizedInstance = "";
    private ScheduledFuture<?> monitor;

    static boolean shouldAutoRestore(String savedInstance, String currentInstance, boolean ready,
                                     String savedTsMode, boolean savedLan) {
        if (!ready || currentInstance == null || currentInstance.isEmpty()) return false;
        if (!currentInstance.equals(savedInstance)) return false;
        return savedLan || "serve".equals(savedTsMode) || "funnel".equals(savedTsMode);
    }

    HostNetwork(MemoBatonHostService host, SharedPreferences prefs, ScheduledExecutorService lifecycle) {
        this.host = host;
        this.prefs = prefs;
        this.lifecycle = lifecycle;
        prefs.edit().putBoolean(PREF_EXTERNAL_ACCESS, false).putString(PREF_ADVERTISED_URLS, "[]")
                .putString(TailscaleBridge.PREF_TAILSCALE_MODE, "off").apply();
        TailscaleBridge.clearStalePrefState(host);
    }

    static int validate(String action, String expected, String current, boolean ready) {
        if (!"lan_on".equals(action) && !"lan_off".equals(action) && !"serve".equals(action)
                && !"funnel".equals(action) && !"off".equals(action)
                && !"login".equals(action) && !"refresh".equals(action)) return R.string.net_unknown;
        if (current.isEmpty() || !current.equals(expected)) return R.string.net_switched;
        if (!ready && !"off".equals(action) && !"lan_off".equals(action)) return R.string.net_unready;
        return 0;
    }

    static String safeHttps(String raw, boolean login) {
        if (raw == null) return "";
        try {
            URI url = URI.create(raw);
            String name = url.getHost();
            if (!"https".equals(url.getScheme()) || name == null || url.getRawUserInfo() != null
                    || (url.getPort() != -1 && url.getPort() != 443) || url.getRawFragment() != null) return "";
            if (login) return "login.tailscale.com".equals(name) ? raw : "";
            if (!name.endsWith(".ts.net") || url.getRawQuery() != null
                    || !(url.getPath().isEmpty() || "/".equals(url.getPath()))) return "";
            return "https://" + name;
        } catch (IllegalArgumentException e) {
            return "";
        }
    }

    // Validate the actual Memo Host boundary without HTTP proxies, redirects or credentials.
    // Core's tiny identity reply is fixed-length, so bound the entire wire response.
    static boolean accepts(String ip, int port, String authority, String expected) {
        if (expected.isEmpty() || !authority.matches("[A-Za-z0-9.:-]+")) return false;
        try (Socket socket = new Socket()) {
            socket.connect(new InetSocketAddress(ip, port), 1000);
            socket.setSoTimeout(1000);
            String request = "GET /api/instance HTTP/1.0\r\nHost: " + authority + "\r\nConnection: close\r\n\r\n";
            socket.getOutputStream().write(request.getBytes(StandardCharsets.US_ASCII));
            InputStream input = socket.getInputStream();
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            byte[] part = new byte[1024];
            for (int count; (count = input.read(part)) >= 0;) {
                if (bytes.size() + count > 8192) return false;
                bytes.write(part, 0, count);
            }
            String reply = bytes.toString("UTF-8");
            int split = reply.indexOf("\r\n\r\n");
            if (split < 0 || !(reply.startsWith("HTTP/1.0 200 ") || reply.startsWith("HTTP/1.1 200 "))) return false;
            return expected.equals(TargetPrefsStore.parseJsonObject(reply.substring(split + 4)).get("instance_id"));
        } catch (IOException | IllegalArgumentException e) {
            return false;
        }
    }

    /** Verify that the public Funnel HTTPS URL actually reaches this hub instance. */
    static boolean publicAccepts(String httpsUrl, String expected) {
        if (httpsUrl == null || httpsUrl.isEmpty() || expected == null || expected.isEmpty()) return false;
        HttpURLConnection conn = null;
        try {
            URL target = new URL(httpsUrl + "/api/instance");
            conn = (HttpURLConnection) target.openConnection();
            conn.setInstanceFollowRedirects(false);
            conn.setUseCaches(false);
            conn.setConnectTimeout(5000);
            conn.setReadTimeout(5000);
            if (conn.getResponseCode() != 200) return false;
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            try (InputStream input = conn.getInputStream()) {
                byte[] part = new byte[1024];
                for (int count; (count = input.read(part)) >= 0;) {
                    if (bytes.size() + count > 8192) return false;
                    bytes.write(part, 0, count);
                }
            }
            return expected.equals(TargetPrefsStore.parseJsonObject(bytes.toString("UTF-8")).get("instance_id"));
        } catch (IOException | IllegalArgumentException e) {
            return false;
        } finally {
            if (conn != null) conn.disconnect();
        }
    }

    private void clearFunnelProbe() {
        funnelVerifiedUrl = "";
        funnelFailedUrl = "";
        funnelProbeUrl = "";
        Thread t = funnelProbeThread;
        funnelProbeThread = null;
        if (t != null && t.isAlive()) {
            t.interrupt();
        }
    }

    private void ensureFunnelProbe(String url, String expected) {
        if (url.isEmpty() || expected.isEmpty() || url.equals(funnelFailedUrl)) return;
        Thread existing = funnelProbeThread;
        if (url.equals(funnelProbeUrl) && existing != null && existing.isAlive()) return;
        funnelProbeUrl = url;
        Thread probe = new Thread(() -> {
            int attempts = 0;
            while (!Thread.currentThread().isInterrupted()
                    && attempts < MAX_FUNNEL_PROBE_ATTEMPTS
                    && url.equals(registeredUrl)
                    && "funnel".equals(TailscaleBridge.savedMode(host))
                    && expected.equals(instance())
                    && !url.equals(funnelVerifiedUrl)) {
                attempts++;
                if (publicAccepts(url, expected)) {
                    funnelVerifiedUrl = url;
                    funnelFailedUrl = "";
                    funnelProbeUrl = "";
                    try {
                        lifecycle.execute(this::check);
                    } catch (java.util.concurrent.RejectedExecutionException ignored) {
                    }
                    return;
                }
                if (attempts < MAX_FUNNEL_PROBE_ATTEMPTS) {
                    try {
                        Thread.sleep(3000L);
                    } catch (InterruptedException e) {
                        return;
                    }
                }
            }
            if (url.equals(funnelProbeUrl)) {
                funnelProbeUrl = "";
                if (!Thread.currentThread().isInterrupted()
                        && attempts >= MAX_FUNNEL_PROBE_ATTEMPTS
                        && url.equals(registeredUrl)
                        && "funnel".equals(TailscaleBridge.savedMode(host))
                        && expected.equals(instance())
                        && !url.equals(funnelVerifiedUrl)) {
                    funnelFailedUrl = url;
                    tunnelError = NativeStrings.get(host, R.string.net_funnel_timeout);
                    try {
                        lifecycle.execute(this::check);
                    } catch (java.util.concurrent.RejectedExecutionException ignored) {
                    }
                }
            }
        }, "MemoBatonFunnelProbe");
        probe.setDaemon(true);
        funnelProbeThread = probe;
        probe.start();
    }

    private String instance() {
        return "local".equals(prefs.getString(PREF_MODE, "")) ? getRustInstanceId(host) : "";
    }

    private String loginUrl() {
        if ("off".equals(TailscaleBridge.savedMode(host))
                || !"needs_login".equals(prefs.getString(TailscaleBridge.PREF_TAILSCALE_STATE, ""))) return "";
        return TailscaleBridge.loginUrl();
    }

    private boolean ready() {
        return host.localRustAlive() && isRustRequireTokenEnabled() && isLocalAuthReady(host, RUNTIME_RUST);
    }

    synchronized String command(String action, String expected) {
        if (action == null) return snapshot(null);
        int reason = validate(action, expected, instance(), ready());
        if (reason != 0) return snapshot(NativeStrings.get(host, reason));
        if (!pending.isEmpty()) return snapshot(NativeStrings.get(host, R.string.net_busy));
        if ("login".equals(action)) {
            String url = loginUrl();
            if (url.isEmpty()) return snapshot(NativeStrings.get(host, R.string.net_login));
            TailscaleBridge.openExternalUrl(host, url);
            return snapshot(null);
        }
        pending = action;
        try {
            lifecycle.execute(() -> {
                try {
                    if (validate(action, expected, instance(), ready()) != 0) return;
                    if ("lan_on".equals(action) || "serve".equals(action) || "funnel".equals(action)) {
                        authorizedInstance = expected;
                    }
                    if ("lan_off".equals(action)) {
                        prefs.edit().putBoolean(PREF_SAVED_LAN_ENABLED, false).apply();
                    } else if ("off".equals(action)) {
                        prefs.edit().putString(PREF_SAVED_TAILSCALE_MODE, "off").apply();
                    }
                    if (action.startsWith("lan_")) {
                        lanError = "";
                        List<String> ips = "lan_on".equals(action) ? discoverAdvertisedIps() : Collections.emptyList();
                        if ("lan_on".equals(action) && ips.isEmpty()) {
                            lanError = NativeStrings.get(host, R.string.net_wifi);
                        } else if (!ips.equals(lanIps)) {
                            lanIps = ips;
                            rebind();
                        }
                        if ("lan_on".equals(action) && !lanIps.isEmpty()) {
                            prefs.edit()
                                    .putBoolean(PREF_SAVED_LAN_ENABLED, true)
                                    .putString(PREF_SAVED_EXPOSURE_INSTANCE, expected)
                                    .apply();
                        }
                    } else if ("off".equals(action)) {
                        tunnelError = "";
                        clearFunnelProbe();
                        TailscaleBridge.disable();
                    } else if ("serve".equals(action) || "funnel".equals(action)) {
                        tunnelError = "";
                        clearFunnelProbe();
                        TailscaleBridge.enable(action, CORE_PORT);
                        if (!"off".equals(TailscaleBridge.savedMode(host))) {
                            prefs.edit()
                                    .putString(PREF_SAVED_TAILSCALE_MODE, action)
                                    .putString(PREF_SAVED_EXPOSURE_INSTANCE, expected)
                                    .apply();
                        }
                    }
                    check();
                    if (monitor == null && (!lanIps.isEmpty() || !"off".equals(TailscaleBridge.savedMode(host)))) {
                        monitor = lifecycle.scheduleWithFixedDelay(this::check, 3, 3, TimeUnit.SECONDS);
                    }
                } finally {
                    pending = "";
                }
            });
            return snapshot(null);
        } catch (java.util.concurrent.RejectedExecutionException e) {
            pending = "";
            return snapshot(NativeStrings.get(host, R.string.net_stop));
        }
    }

    // Executed on the same thread that starts and stops the Core.
    private void check() {
        boolean tunnel = !"off".equals(TailscaleBridge.savedMode(host));
        if (instance().isEmpty() || !ready()
                || (!authorizedInstance.isEmpty() && !instance().equals(authorizedInstance))) {
            boolean exposed = !lanIps.isEmpty() || !registeredUrl.isEmpty();
            close();
            if (exposed && host.localRustAlive()) host.stopExposedCore();
            return;
        }
        if (!lanIps.isEmpty() && !lanIps.equals(discoverAdvertisedIps())) {
            lanError = NativeStrings.get(host, R.string.net_changed);
            lanIps = Collections.emptyList();
            rebind();
        }
        if (tunnel) TailscaleBridge.statusJson();
        String mode = tunnel ? TailscaleBridge.savedMode(host) : "off";
        String url = tunnel ? safeHttps(TailscaleBridge.liveUrl(host), false) : "";
        String nextMode = url.isEmpty() ? "off" : mode;
        if (!url.equals(registeredUrl) || !nextMode.equals(registeredMode)) {
            // The Rust loopback Host guard needs this exact DNS name. Keep the listener
            // private when only tsnet is enabled. Do not overwrite the user's URL list.
            clearFunnelProbe();
            verifiedUrl = "";
            registeredUrl = url;
            registeredMode = nextMode;
            rebind();
        }
        if (tunnel && "funnel".equals(TailscaleBridge.savedMode(host)) && !registeredUrl.isEmpty() && verifiedUrl.isEmpty()) {
            if (registeredUrl.equals(funnelVerifiedUrl)) {
                verifiedUrl = registeredUrl;
            } else if (!registeredUrl.equals(funnelFailedUrl)) {
                ensureFunnelProbe(registeredUrl, instance());
            }
        }
        if (lanIps.isEmpty() && !tunnel && monitor != null) {
            monitor.cancel(false);
            monitor = null;
        }
    }

    private void rebind() {
        verifiedUrl = "";
        if (!host.rebindNetwork()) return;
        for (String ip : lanIps) {
            if (accepts(ip, CORE_PORT, ip + ":" + CORE_PORT, instance())) continue;
            lanError = NativeStrings.get(host, R.string.net_verify);
            lanIps = Collections.emptyList();
            host.rebindNetwork();
            break;
        }
        if (!registeredUrl.isEmpty()) {
            String dns = URI.create(registeredUrl).getHost();
            if (accepts("127.0.0.1", CORE_PORT, dns, instance())) {
                if ("funnel".equals(TailscaleBridge.savedMode(host))) {
                    if (registeredUrl.equals(funnelVerifiedUrl)) {
                        verifiedUrl = registeredUrl;
                    } else {
                        verifiedUrl = "";
                        if (!registeredUrl.equals(funnelFailedUrl)) {
                            ensureFunnelProbe(registeredUrl, instance());
                        }
                    }
                } else {
                    verifiedUrl = registeredUrl;
                }
            } else {
                clearFunnelProbe();
                tunnelError = NativeStrings.get(host, R.string.net_domain);
                TailscaleBridge.disable();
                registeredUrl = "";
                registeredMode = "off";
                host.rebindNetwork();
            }
        }
    }

    void verifyInstance(String actual) {
        if (!authorizedInstance.isEmpty() && !authorizedInstance.equals(actual)) {
            close();
            lanError = NativeStrings.get(host, R.string.net_instance);
        }
    }

    List<String> lanIps() {
        if (!lanIps.isEmpty() && !lanIps.equals(discoverAdvertisedIps())) {
            lanIps = Collections.emptyList();
            lanError = NativeStrings.get(host, R.string.net_reopen);
        }
        return lanIps;
    }

    String registeredUrl() {
        return registeredUrl;
    }

    String registeredMode() {
        return registeredMode;
    }

    boolean rollbackFailedExposure() {
        if (lanIps.isEmpty() && registeredUrl.isEmpty()) return false;
        if (!lanIps.isEmpty()) lanError = NativeStrings.get(host, R.string.net_lan);
        if (!registeredUrl.isEmpty()) tunnelError = NativeStrings.get(host, R.string.net_tunnel);
        close();
        return true;
    }

    void resetRestoreFlag() {
        restored = false;
    }

    // Executed on the lifecycle thread after local Memo Core becomes ready.
    void restoreSavedExposures() {
        if (restored) return;
        String id = instance();
        boolean isReady = ready();
        String savedInst = prefs.getString(PREF_SAVED_EXPOSURE_INSTANCE, "").trim();
        String savedTs = prefs.getString(PREF_SAVED_TAILSCALE_MODE, "off");
        boolean savedLan = prefs.getBoolean(PREF_SAVED_LAN_ENABLED, false);
        if (!shouldAutoRestore(savedInst, id, isReady, savedTs, savedLan)) {
            if (!id.isEmpty() && isReady) {
                restored = true;
            }
            return;
        }
        restored = true;
        authorizedInstance = id;
        if (savedLan) {
            lanError = "";
            List<String> ips = discoverAdvertisedIps();
            if (!ips.isEmpty()) {
                lanIps = ips;
                rebind();
            } else {
                lanError = NativeStrings.get(host, R.string.net_wifi);
            }
        }
        if ("serve".equals(savedTs) || "funnel".equals(savedTs)) {
            tunnelError = "";
            clearFunnelProbe();
            TailscaleBridge.enable(savedTs, CORE_PORT);
        }
        check();
        if (monitor == null && (!lanIps.isEmpty() || !"off".equals(TailscaleBridge.savedMode(host)))) {
            monitor = lifecycle.scheduleWithFixedDelay(this::check, 3, 3, TimeUnit.SECONDS);
        }
    }

    void close() {
        authorizedInstance = "";
        if (monitor != null) {
            monitor.cancel(false);
            monitor = null;
        }
        if (!"off".equals(TailscaleBridge.savedMode(host))) TailscaleBridge.disable();
        clearFunnelProbe();
        verifiedUrl = "";
        registeredUrl = "";
        registeredMode = "off";
        lanIps = Collections.emptyList();
        prefs.edit().putBoolean(PREF_EXTERNAL_ACCESS, false).putString(PREF_ADVERTISED_URLS, "[]").apply();
    }

    private String snapshot(String error) {
        try {
            JSONObject value = new JSONObject();
            if (error != null) value.put("error", error);
            String id = instance();
            boolean active = !id.isEmpty() && ready();
            boolean changing = pending.startsWith("lan_");
            boolean enabled = active && prefs.getBoolean(PREF_EXTERNAL_ACCESS, false) && !changing;
            String state = changing ? ("lan_on".equals(pending) ? "starting" : "stopping")
                    : !lanError.isEmpty() ? "error" : enabled ? "running" : "off";
            List<String> urls = new ArrayList<>();
            if (enabled) for (String ip : lanIps) urls.add("http://" + ip + ":" + CORE_PORT);
            String mode = TailscaleBridge.savedMode(host);
            String tsState = prefs.getString(TailscaleBridge.PREF_TAILSCALE_STATE, "off");
            String message = tunnelError;
            if ("off".equals(pending)) {
                tsState = "stopping";
            } else if ("serve".equals(pending) || "funnel".equals(pending)) {
                mode = pending;
                tsState = "starting";
            } else if ("off".equals(mode)) {
                tsState = message.isEmpty() ? "off" : "error";
            } else if ("error".equals(tsState)) {
                message = NativeStrings.get(host, R.string.net_ts);
            } else if ("needs_login".equals(tsState) && loginUrl().isEmpty()) {
                message = NativeStrings.get(host, R.string.net_wait);
            } else if ("running".equals(tsState)) {
                String live = safeHttps(TailscaleBridge.liveUrl(host), false);
                if (live.isEmpty()) {
                    message = NativeStrings.get(host, R.string.net_https);
                    tsState = "error";
                } else if (live.equals(funnelFailedUrl) || (!message.isEmpty() && verifiedUrl.isEmpty())) {
                    tsState = "error";
                } else if (!active || !verifiedUrl.equals(live)) {
                    tsState = "starting";
                }
            }
            return value.put("available", active || (!id.isEmpty() && !pending.isEmpty()))
                    .put("instance_id", id).put("lan_enabled", enabled).put("lan_state", state)
                    .put("lan_urls", new JSONArray(urls)).put("lan_error", lanError)
                    .put("tailscale_mode", mode).put("tailscale_state", tsState)
                    .put("tailscale_url", "running".equals(tsState) ? verifiedUrl : "")
                    .put("tailscale_error", message).put("can_login", active && !loginUrl().isEmpty()).toString();
        } catch (org.json.JSONException e) {
            return "{\"error\":" + JSONObject.quote(NativeStrings.get(host, R.string.net_state)) + "}";
        }
    }
}
