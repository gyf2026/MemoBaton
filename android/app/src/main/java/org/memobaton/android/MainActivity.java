package org.memobaton.android;

import android.Manifest;
import android.app.Activity;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.util.Base64;
import android.util.Log;
import android.graphics.Color;
import android.provider.Settings;
import android.widget.Toast;

import androidx.core.graphics.ColorUtils;
import androidx.core.graphics.Insets;
import androidx.core.view.ViewCompat;
import androidx.core.view.WindowCompat;
import androidx.core.view.WindowInsetsCompat;
import androidx.core.view.WindowInsetsControllerCompat;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import com.google.zxing.client.android.Intents.Scan;
import com.journeyapps.barcodescanner.CaptureActivity;
import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URL;
import java.net.URLDecoder;
import java.net.URLEncoder;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.regex.Pattern;

public final class MainActivity extends Activity {
    private static final int PICK_RULE = 121;
    private final RulePicker rulePicker = new RulePicker();
    private static final int SCAN_PAIRING = 120;
    private static final String MODE_REMOTE = "remote";
    private static final String MODE_LOCAL = "local";
    private static final String LOOPBACK_URL = MemoBatonHostService.LOOPBACK_URL;
    private static final String MOBILE_POLICY = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
            + "img-src 'self' data: blob:; media-src 'self' blob:; object-src 'none'; base-uri 'none'; "
            + "frame-src 'none'; form-action 'none'; connect-src 'none'";
    private static final String MOBILE_HOST = "memobaton-mobile.local";
    private static final String MOBILE_ORIGIN = "https://" + MOBILE_HOST;
    private static final String MOBILE_HOME_URL = MOBILE_ORIGIN + "/";
    private static final String MOBILE_ASSET_ROOT = "mobile";
    private static final String PREF_MODE = MemoBatonHostService.PREF_MODE;
    private static final String PREF_REMOTE_URL = MemoBatonHostService.PREF_REMOTE_URL;
    private static final String PREF_LOOPBACK_URL = MemoBatonHostService.PREF_LOOPBACK_URL;
    private static final String PREF_NOTIFICATIONS_REQUESTED = "notifications_requested";
    private static final String PREF_MIC_REQUESTED = "mic_permission_requested";
    private static final int MAX_PROXY_RESPONSE_BYTES = 4 * 1024 * 1024;
    private static final Pattern PAIRING_PARAM_REDACT_PATTERN =
            Pattern.compile("([?&#])(pair_url|pair|center_invite_url|center-invite|token|code|secret)=[^&\\s#]*", Pattern.CASE_INSENSITIVE);
    private static final Pattern ENCODED_PAIRING_PARAM_REDACT_PATTERN =
            Pattern.compile("(%3f|%26|%23)(pair_url|pair|center_invite_url|center-invite|token|code|secret)%3d(?:(?!%26|%23)[^&\\s#])*", Pattern.CASE_INSENSITIVE);
    private static final Set<String> ALLOWED_PROXY_HEADERS = new java.util.HashSet<>(java.util.Arrays.asList(
            "authorization",
            "x-memobaton-admin",
            "x-memobaton-instance-id",
            "x-memobaton-pair-secret",
            "x-memophin-admin",
            "x-memophin-instance-id",
            "x-memophin-pair-secret",
            "range",
            "content-type",
            "accept",
            "accept-language",
            "recording-id",
            "recorded-at-ms",
            "device-now-ms",
            "source-name"
    ));

    private SharedPreferences prefs;
    private AppUpdater appUpdater;
    private FrameLayout root;
    private WebView web;
    private final ExecutorService io = Executors.newFixedThreadPool(8);
    private VoiceSampleSession sample;
    private volatile String currentMainFrameUrl = "";
    private volatile boolean webPageLoaded = false;
    private volatile boolean activityResumed;
    private boolean microphoneResultPending;

    private final SharedPreferences.OnSharedPreferenceChangeListener prefListener =
            (sharedPreferences, key) -> runOnUiThread(() -> {
                if (MemoBatonHostService.STATE.equals(key)) {
                    String hostState = sharedPreferences.getString(MemoBatonHostService.STATE, "");
                    if ("core-runtime-ready".equals(hostState)) {
                        syncLocalRustActiveInstanceId();
                    }
                    notifyMobileStateChanged("host_state:" + (hostState == null ? "" : hostState));
                } else if (MemoBatonHostService.PREF_RUST_INSTANCE_ID.equals(key)) {
                    syncLocalRustActiveInstanceId();
                    notifyMobileStateChanged("rust_instance_id");
                } else if (MemoBatonHostService.PREF_RECORDING_STATE.equals(key)) {
                    String recState = sharedPreferences.getString(MemoBatonHostService.PREF_RECORDING_STATE, "");
                    if (ContinuousRecorder.STATE_IDLE.equals(recState) && appUpdater != null) {
                        appUpdater.onRecordingStopped();
                    }
                    notifyMobileStateChanged("recording_state");
                }
            });

    @Override
    public void onCreate(Bundle state) {
        super.onCreate(state);
        MemoBatonHostService.clearOrphanNotifications(this);
        appUpdater = new AppUpdater(this, () -> runOnUiThread(() -> notifyMobileStateChanged("app_update")));
        prefs = MemoBatonHostService.openPrefs(this);
        SecureTokenStore.get(this).quarantineLegacyToken(prefs);
        SecureTokenStore.get(this).quarantineLegacyToken(getSharedPreferences(MemoBatonHostService.LEGACY_PREFS, MODE_PRIVATE));
        SharedPreferences.Editor initEd = prefs.edit()
                .putBoolean("webview_started", true)
                .putString(PREF_LOOPBACK_URL, LOOPBACK_URL);
        if (!prefs.contains(PREF_MODE)) {
            initEd.putString(PREF_MODE, MODE_LOCAL);
        }
        if (!MemoBatonHostService.isRecorderSessionActive()) {
            initEd.putString(MemoBatonHostService.PREF_RECORDING_STATE, ContinuousRecorder.STATE_IDLE)
                    .putString(MemoBatonHostService.PREF_RECORDING_ERROR, "");
        }
        initEd.apply();
        TargetPrefsStore.TargetDescriptor persistedActive =
                TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(this));
        if (persistedActive != null) {
            String mode = normalizeMode(persistedActive.mode);
            SharedPreferences.Editor syncEd = prefs.edit()
                    .putString(PREF_MODE, mode)
                    .putString(MemoBatonHostService.PREF_ACTIVE_TARGET_ID, persistedActive.id)
                    .putString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, persistedActive.instanceId);
            if (MODE_REMOTE.equals(mode) && !persistedActive.baseUrl.isEmpty()) {
                syncEd.putString(PREF_REMOTE_URL, persistedActive.baseUrl);
            }
            syncEd.apply();
        }

        sample = new VoiceSampleSession(getApplicationContext());
        WindowCompat.setDecorFitsSystemWindows(getWindow(), false);
        root = new FrameLayout(this);
        ViewCompat.setOnApplyWindowInsetsListener(root, (view, insets) -> {
            // Keep WebView inside the safe area. Combine overlapping IME and bar insets once.
            Insets safe = insets.getInsets(WindowInsetsCompat.Type.systemBars()
                    | WindowInsetsCompat.Type.displayCutout() | WindowInsetsCompat.Type.ime());
            view.setPadding(safe.left, safe.top, safe.right, safe.bottom);
            return WindowInsetsCompat.CONSUMED;
        });
        WebView.setWebContentsDebuggingEnabled(
                (getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0);
        web = new WebView(this);
        web.getSettings().setSupportZoom(false);
        web.getSettings().setJavaScriptEnabled(true);
        web.getSettings().setDomStorageEnabled(true);
        web.getSettings().setAllowFileAccess(false);
        web.getSettings().setAllowContentAccess(false);
        web.setWebViewClient(new WebViewClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                Uri uri = request == null ? null : request.getUrl();
                if (isMobileAssetUri(uri)) {
                    return serveMobileAsset(uri);
                }
                return plainResponse(403, "Forbidden", "bundled_assets_only");
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                // A JavascriptInterface is injected into every frame. Never load remote HTML.
                Uri uri = request == null ? null : request.getUrl();
                if (request != null && request.isForMainFrame() && !isMobileAssetUri(uri)
                        && uri != null && isAllowedExternalHubUrl(uri.toString())) {
                    openInSystemBrowser(uri);
                    return true;
                }
                return request == null || !request.isForMainFrame() || !isMobileAssetUri(uri);
            }

            @Override
            public void onPageStarted(WebView view, String url, android.graphics.Bitmap favicon) {
                rulePicker.cancel();
                currentMainFrameUrl = stripFragment(url);
                webPageLoaded = false;
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                webPageLoaded = isMobileOriginContext();
            }
        });
        web.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(WebView view, ValueCallback<Uri[]> callback, FileChooserParams params) {
                if (view != web || !activityResumed || !webPageLoaded || !isMobileOriginContext()
                        || params.getMode() != FileChooserParams.MODE_OPEN || params.isCaptureEnabled()
                        || !rulePicker.begin(params.getAcceptTypes(), callback)) return false;
                try {
                    startActivityForResult(new Intent(Intent.ACTION_GET_CONTENT)
                            .addCategory(Intent.CATEGORY_OPENABLE).setType("application/json"), PICK_RULE);
                } catch (android.content.ActivityNotFoundException | SecurityException e) {
                    rulePicker.returned();
                    rulePicker.cancel();
                }
                return true;
            }
        });
        web.addJavascriptInterface(new Bridge(), "memobatonAndroid");
        root.addView(web);
        setContentView(root);
        applyBarColor(Color.WHITE);
        TailscaleBridge.bindContext(getApplicationContext());
        prefs.registerOnSharedPreferenceChangeListener(prefListener);
        loadIndependentMobileUi(consumePairingIntentHash(getIntent()));
        if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::handleBack);
        }
    }

    // Android 13+ registers the platform gesture callback in onCreate.
    // The legacy callback remains necessary on Android 8–12.
    @android.annotation.SuppressLint("GestureBackNavigation")
    @Override
    public void onBackPressed() {
        handleBack();
    }

    private void handleBack() {
        if (!webPageLoaded || !isMobileOriginContext()) {
            moveTaskToBack(true);
            return;
        }
        web.evaluateJavascript("window.dispatchEvent(new Event('memobaton:back',{cancelable:true}))",
                result -> {
                    // The mobile router consumes dialogs and child routes before yielding at a tab root.
                    if ("true".equals(result) && activityResumed) moveTaskToBack(true);
                });
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        String hash = consumePairingIntentHash(intent);
        if (!hash.isEmpty()) presentPairing(hash);
    }

    private void presentPairing(String hash) {
        rulePicker.cancel();
        if (webPageLoaded && isMobileOriginContext()) {
            web.evaluateJavascript("window.dispatchEvent(new CustomEvent('memobaton:pair',{detail:{hash:"
                    + JSONObject.quote(hash) + "}}))", null);
        } else {
            loadIndependentMobileUi(hash);
        }
    }

    private void scanError(String message) {
        if (webPageLoaded && isMobileOriginContext()) {
            web.evaluateJavascript("window.dispatchEvent(new CustomEvent('memobaton:pair-error',{detail:{message:"
                    + JSONObject.quote(message) + "}}))", null);
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == PICK_RULE) {
            ValueCallback<Uri[]> pending = rulePicker.returned();
            if (pending == null) return;
            Uri uri = resultCode == RESULT_OK && data != null && data.getClipData() == null
                    ? data.getData() : null;
            if (uri == null || !"content".equals(uri.getScheme())) {
                rulePicker.cancel();
                return;
            }
            io.execute(() -> {
                Uri[] selection = readableRule(uri) ? new Uri[]{uri} : null;
                runOnUiThread(() -> rulePicker.finish(pending,
                        webPageLoaded && isMobileOriginContext() ? selection : null));
            });
            return;
        }
        if (requestCode != SCAN_PAIRING) return;
        if (resultCode == RESULT_OK && data != null) {
            String code = data.getStringExtra(Scan.RESULT);
            String hash = scanPairingHash(code);
            if (!hash.isEmpty()) presentPairing(hash);
            else scanError(NativeStrings.get(MainActivity.this, R.string.scan_invalid));
        } else if (data != null && data.getBooleanExtra(Scan.MISSING_CAMERA_PERMISSION, false)) {
            scanError(NativeStrings.get(MainActivity.this, R.string.camera_denied));
        }
    }

    private boolean readableRule(Uri uri) {
        try {
            if (!"application/json".equals(getContentResolver().getType(uri))) return false;
            try (android.content.res.AssetFileDescriptor file = getContentResolver().openAssetFileDescriptor(uri, "r")) {
                return file != null && file.getLength() <= 256000;
            }
        } catch (IOException | RuntimeException e) {
            return false;
        }
    }

    static final class RulePicker {
        private ValueCallback<Uri[]> callback;
        // Keep the request code reserved until the system picker returns, even after navigation.
        private boolean outstanding;

        ValueCallback<Uri[]> returned() {
            if (!outstanding) return null;
            outstanding = false;
            return callback;
        }

        boolean begin(String[] types, ValueCallback<Uri[]> next) {
            if (outstanding || callback != null || types == null || types.length != 1
                    || !("application/json".equals(types[0]) || ".json".equals(types[0]))) return false;
            outstanding = true;
            callback = next;
            return true;
        }

        void finish(ValueCallback<Uri[]> expected, Uri[] value) {
            if (callback == null || callback != expected) return;
            callback = null;
            expected.onReceiveValue(value);
        }

        void cancel() {
            finish(callback, null);
        }
    }

    private void loadIndependentMobileUi(String hashFragment) {
        rulePicker.cancel();
        webPageLoaded = false;
        currentMainFrameUrl = MOBILE_HOME_URL;
        if (hashFragment != null && !hashFragment.isEmpty()) {
            web.loadUrl(MOBILE_HOME_URL + hashFragment);
        } else {
            web.loadUrl(MOBILE_HOME_URL);
        }
    }

    private String consumePairingIntentHash(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return "";
        }
        Uri data = intent.getData();
        intent.setData(null);
        if (data == null) {
            return "";
        }
        String raw = data.toString();
        String pair = pairingHash(extractPairingFromIntentUri(raw));
        if (!pair.isEmpty()) return pair;
        return centerInviteHash(parseHttpCenterInviteUrl(raw));
    }

    static String pairingHash(PairingIntentData parsed) {
        // The bundled asset origin cannot identify the sender of a bare secret.
        if (parsed == null || !isAllowedPairingOrProbeTargetUrl(parsed.baseUrl)) return "";
        try {
            URI base = URI.create(parsed.baseUrl);
            if (base.getRawQuery() != null || base.getRawFragment() != null) return "";
            String link = parsed.baseUrl + "/#pair=" + URLEncoder.encode(parsed.secret, "UTF-8");
            return "#pair_url=" + URLEncoder.encode(link, "UTF-8");
        } catch (Exception e) {
            return "";
        }
    }

    static final class PairingIntentData {
        final String baseUrl;
        final String secret;

        PairingIntentData(String baseUrl, String secret) {
            this.baseUrl = baseUrl;
            this.secret = secret;
        }
    }

    static String scanPairingHash(String code) {
        PairingIntentData custom = extractPairingFromIntentUri(code);
        String pair = pairingHash(custom != null ? custom : parseHttpPairingUrl(code));
        if (!pair.isEmpty()) return pair;
        return centerInviteHash(parseHttpCenterInviteUrl(code));
    }

    static String centerInviteHash(String cleanUrl) {
        if (cleanUrl == null || cleanUrl.isEmpty()) return "";
        try {
            return "#center_invite_url=" + URLEncoder.encode(cleanUrl, "UTF-8");
        } catch (Exception e) {
            return "";
        }
    }

    static String parseHttpCenterInviteUrl(String candidate) {
        if (candidate == null || candidate.length() > 8192) return "";
        try {
            String trimmed = candidate.trim();
            URI parsed = URI.create(trimmed);
            String scheme = parsed.getScheme();
            if (scheme == null || (!"http".equalsIgnoreCase(scheme) && !"https".equalsIgnoreCase(scheme))) {
                return "";
            }
            if (parsed.getHost() == null || parsed.getUserInfo() != null || parsed.getRawQuery() != null) return "";
            String fragment = parsed.getRawFragment();
            String val = getRawQueryParam(fragment, "center-invite");
            if (val == null || val.trim().isEmpty()) return "";
            String[] parts = val.trim().split("\\.");
            if (parts.length != 3) return "";
            String inviteId = parts[0];
            String secret = parts[1];
            String pubHex = parts[2];
            if (inviteId.isEmpty() || secret.length() < 32 || pubHex.length() != 64) return "";
            for (int i = 0; i < pubHex.length(); i++) {
                char c = pubHex.charAt(i);
                boolean isHex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
                if (!isHex) return "";
            }
            int hashIdx = trimmed.indexOf('#');
            if (hashIdx <= 0) return "";
            String base = trimmed.substring(0, hashIdx).trim().replaceAll("/+$", "");
            if (normalizedOrigin(base) == null || !isAllowedPairingOrProbeTargetUrl(base)) return "";
            return base + "/#center-invite=" + inviteId + "." + secret + "." + pubHex.toLowerCase(java.util.Locale.ROOT);
        } catch (Exception e) {
            return "";
        }
    }

    static PairingIntentData extractPairingFromIntentUri(String rawUri) {
        if (rawUri == null || rawUri.trim().isEmpty()) return null;
        try {
            URI uri = URI.create(rawUri.trim());
            String scheme = uri.getScheme();
            String host = uri.getHost();
            if (scheme == null || host == null) return null;
            String suffix = "isolated".equals(BuildConfig.BUILD_TYPE) ? "-isolated" : "";
            boolean validScheme = ("memobaton" + suffix).equalsIgnoreCase(scheme)
                    || ("memophin" + suffix).equalsIgnoreCase(scheme);
            if (!validScheme || !"pair".equalsIgnoreCase(host)) return null;
            if (uri.getUserInfo() != null) return null;

            String fragment = uri.getRawFragment();
            if (fragment != null && !fragment.isEmpty()) {
                String secret = extractPairParam(fragment);
                if (secret != null) {
                    return new PairingIntentData("", secret);
                }
            }

            String query = uri.getRawQuery();
            if (query != null && !query.isEmpty()) {
                String encodedUrl = getRawQueryParam(query, "url");
                if (encodedUrl != null && !encodedUrl.isEmpty()) {
                    return parseHttpPairingUrl(encodedUrl);
                }
                String directPair = getRawQueryParam(query, "pair");
                if (isValidPairingSecret(directPair)) {
                    String baseParam = getRawQueryParam(query, "base");
                    String normalizedBase = "";
                    if (baseParam != null && !baseParam.isEmpty()) {
                        if (normalizedOrigin(baseParam) == null) return null;
                        normalizedBase = baseParam.trim().replaceAll("/+$", "");
                    }
                    return new PairingIntentData(normalizedBase, directPair.trim());
                }
            }
            return null;
        } catch (Exception e) {
            return null;
        }
    }

    static PairingIntentData parseHttpPairingUrl(String candidate) {
        if (candidate == null || candidate.length() > 8192) return null;
        try {
            URI parsed = URI.create(candidate.trim());
            String scheme = parsed.getScheme();
            if (scheme == null || (!"http".equalsIgnoreCase(scheme) && !"https".equalsIgnoreCase(scheme))) {
                return null;
            }
            if (parsed.getHost() == null || parsed.getUserInfo() != null || parsed.getRawQuery() != null) return null;
            String fragment = parsed.getRawFragment();
            String secret = extractPairParam(fragment);
            if (secret == null) return null;
            int hashIdx = candidate.indexOf('#');
            String base = (hashIdx >= 0 ? candidate.substring(0, hashIdx) : candidate).trim().replaceAll("/+$", "");
            if (normalizedOrigin(base) == null) return null;
            return new PairingIntentData(base, secret);
        } catch (Exception e) {
            return null;
        }
    }

    private static String extractPairParam(String rawFragment) {
        if (rawFragment == null || rawFragment.isEmpty()) return null;
        String val = getRawQueryParam(rawFragment, "pair");
        return isValidPairingSecret(val) ? val.trim() : null;
    }

    private static String getRawQueryParam(String raw, String key) {
        if (raw == null || raw.isEmpty() || key == null) return null;
        String[] pairs = raw.split("&");
        for (String pair : pairs) {
            int eq = pair.indexOf('=');
            if (eq <= 0) continue;
            String name = pair.substring(0, eq);
            if (!key.equals(name)) continue;
            try {
                return URLDecoder.decode(pair.substring(eq + 1), "UTF-8");
            } catch (Exception e) {
                return null;
            }
        }
        return null;
    }

    private static boolean isValidPairingSecret(String secret) {
        if (secret == null) return false;
        String trimmed = secret.trim();
        if (trimmed.length() < 8) return false;
        for (int i = 0; i < trimmed.length(); i++) {
            if (Character.isWhitespace(trimmed.charAt(i))) return false;
        }
        return true;
    }

    static String redactUrlForLog(String value) {
        if (value == null || value.isEmpty()) return "";
        String redacted = PAIRING_PARAM_REDACT_PATTERN.matcher(value).replaceAll("$1$2=[REDACTED]");
        redacted = ENCODED_PAIRING_PARAM_REDACT_PATTERN.matcher(redacted).replaceAll("$1$2%3D[REDACTED]");
        return SecureTokenStore.redactTokens(redacted);
    }

    static String stripFragment(String url) {
        if (url == null) return "";
        int hashIdx = url.indexOf('#');
        return hashIdx >= 0 ? url.substring(0, hashIdx) : url;
    }

    private static boolean isMobileAssetUri(Uri uri) {
        if (uri == null) return false;
        String scheme = uri.getScheme();
        String host = uri.getHost();
        return "https".equalsIgnoreCase(scheme) && MOBILE_HOST.equalsIgnoreCase(host)
                && uri.getUserInfo() == null && (uri.getPort() == -1 || uri.getPort() == 443);
    }

    private WebResourceResponse serveMobileAsset(Uri uri) {
        String rawPath = uri.getEncodedPath();
        String normalized = normalizeMobileAssetPath(rawPath);
        if (normalized == null) {
            return plainResponse(403, "Forbidden", "invalid_asset_path");
        }
        String assetPath = MOBILE_ASSET_ROOT + "/" + normalized;
        try {
            InputStream stream = getAssets().open(assetPath);
            Map<String, String> headers = new HashMap<>();
            headers.put("X-Content-Type-Options", "nosniff");
            headers.put("Content-Security-Policy", MOBILE_POLICY);
            if ("index.html".equals(normalized)) {
                headers.put("Cache-Control", "no-store");
            }
            return new WebResourceResponse(
                    mimeTypeForPath(normalized),
                    "UTF-8",
                    200,
                    "OK",
                    headers,
                    stream
            );
        } catch (IOException notFound) {
            // SPA fallback only for extension-less routes; static asset misses return 404.
            if (!hasFileExtension(normalized)) {
                try {
                    InputStream indexStream = getAssets().open(MOBILE_ASSET_ROOT + "/index.html");
                    Map<String, String> headers = new HashMap<>();
                    headers.put("X-Content-Type-Options", "nosniff");
                    headers.put("Content-Security-Policy", MOBILE_POLICY);
                    headers.put("Cache-Control", "no-store");
                    return new WebResourceResponse("text/html", "UTF-8", 200, "OK", headers, indexStream);
                } catch (IOException missingIndex) {
                    return plainResponse(404, "Not Found", "mobile_ui_not_bundled");
                }
            }
            return plainResponse(404, "Not Found", "asset_not_found");
        }
    }

    private static WebResourceResponse plainResponse(int statusCode, String reason, String body) {
        byte[] bytes = body.getBytes(StandardCharsets.UTF_8);
        return new WebResourceResponse(
                "text/plain",
                "UTF-8",
                statusCode,
                reason,
                new HashMap<>(),
                new ByteArrayInputStream(bytes)
        );
    }

    static String normalizeMobileAssetPath(String rawPath) {
        if (rawPath == null || rawPath.isEmpty() || "/".equals(rawPath)) {
            return "index.html";
        }
        String decoded;
        try {
            decoded = URLDecoder.decode(rawPath, "UTF-8");
        } catch (Exception e) {
            return null;
        }
        if (decoded.indexOf('\0') >= 0 || decoded.indexOf('\\') >= 0) {
            return null;
        }
        String loweredRaw = rawPath.toLowerCase(Locale.ROOT);
        if (loweredRaw.contains("%2e") || loweredRaw.contains("%5c") || loweredRaw.contains("%2f")) {
            return null;
        }
        String trimmed = decoded;
        while (trimmed.startsWith("/")) {
            trimmed = trimmed.substring(1);
        }
        if (trimmed.isEmpty()) {
            return "index.html";
        }
        String[] parts = trimmed.split("/");
        List<String> safeParts = new ArrayList<>(parts.length);
        for (String part : parts) {
            if (part.isEmpty() || ".".equals(part)) {
                continue;
            }
            if ("..".equals(part)) {
                return null;
            }
            safeParts.add(part);
        }
        if (safeParts.isEmpty()) {
            return "index.html";
        }
        return String.join("/", safeParts);
    }

    static boolean hasFileExtension(String path) {
        int lastSlash = path.lastIndexOf('/');
        String leaf = lastSlash >= 0 ? path.substring(lastSlash + 1) : path;
        int dot = leaf.lastIndexOf('.');
        return dot > 0 && dot < leaf.length() - 1;
    }

    static String mimeTypeForPath(String path) {
        String lower = path.toLowerCase(Locale.ROOT);
        if (lower.endsWith(".html") || lower.endsWith(".htm")) return "text/html";
        if (lower.endsWith(".js") || lower.endsWith(".mjs")) return "application/javascript";
        if (lower.endsWith(".css")) return "text/css";
        if (lower.endsWith(".svg")) return "image/svg+xml";
        if (lower.endsWith(".json")) return "application/json";
        if (lower.endsWith(".png")) return "image/png";
        if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
        if (lower.endsWith(".webp")) return "image/webp";
        if (lower.endsWith(".ico")) return "image/x-icon";
        if (lower.endsWith(".woff2")) return "font/woff2";
        if (lower.endsWith(".woff")) return "font/woff";
        if (lower.endsWith(".wasm")) return "application/wasm";
        return "application/octet-stream";
    }

    static boolean isAllowedProxyHeader(String headerName) {
        return headerName != null && ALLOWED_PROXY_HEADERS.contains(headerName.toLowerCase(Locale.ROOT));
    }

    static boolean isLoopbackHost(String host) {
        if (host == null) return false;
        String lower = host.toLowerCase(Locale.ROOT);
        return "127.0.0.1".equals(lower)
                || "localhost".equals(lower)
                || "::1".equals(lower)
                || "[::1]".equals(lower);
    }

    // Match the SDK's lan-http literals without resolving a DNS name.
    private static boolean isLanHost(String host) {
        if (host.startsWith("[") && host.endsWith("]")) {
            // URI already checked the IPv6 syntax. Disallow scoped addresses.
            return host.indexOf('%') < 0 && host.toLowerCase(Locale.ROOT).matches("\\[f[cd][0-9a-f]{2}:.*\\]");
        }
        String[] octets = host.split("\\.", -1);
        if (octets.length != 4) return false;
        for (String part : octets) {
            if (!part.matches("0|[1-9][0-9]{0,2}") || Integer.parseInt(part) > 255) return false;
        }
        int first = Integer.parseInt(octets[0]), second = Integer.parseInt(octets[1]);
        return first == 10 || (first == 172 && second >= 16 && second <= 31)
                || (first == 192 && second == 168);
    }

    static boolean isAllowedPairingOrProbeTargetUrl(String urlStr) {
        if (urlStr == null || urlStr.trim().isEmpty()) return false;
        try {
            URI uri = URI.create(urlStr.trim());
            String scheme = uri.getScheme();
            String host = uri.getHost();
            if (scheme == null || host == null || host.isEmpty() || uri.getUserInfo() != null) return false;
            String lowerScheme = scheme.toLowerCase(Locale.ROOT);
            if ("https".equals(lowerScheme)) return true;
            return "http".equals(lowerScheme) && (isLoopbackHost(host) || isLanHost(host));
        } catch (Exception e) {
            return false;
        }
    }

    static boolean isAllowedExternalHubUrl(String urlStr) {
        if (!isAllowedPairingOrProbeTargetUrl(urlStr)) return false;
        try {
            URI uri = URI.create(urlStr.trim());
            return !isLoopbackHost(uri.getHost());
        } catch (Exception e) {
            return false;
        }
    }

    private void openInSystemBrowser(Uri uri) {
        try {
            Intent intent = new Intent(Intent.ACTION_VIEW, uri);
            intent.addCategory(Intent.CATEGORY_BROWSABLE);
            startActivity(intent);
        } catch (android.content.ActivityNotFoundException | SecurityException ignored) {
        }
    }

    static boolean isAllowedCrossOriginPairingOrProbe(String method, String urlStr) {
        if (method == null || urlStr == null || urlStr.trim().isEmpty()) return false;
        if (!isAllowedPairingOrProbeTargetUrl(urlStr)) return false;
        try {
            URI uri = URI.create(urlStr.trim());
            if (uri.getRawQuery() != null || uri.getRawFragment() != null) return false;
            String path = uri.getRawPath();
            if (path == null) return false;
            String upperMethod = method.toUpperCase(Locale.ROOT);
            if ("GET".equals(upperMethod)) {
                return "/api/pair/preview".equals(path)
                        || "/api/instance".equals(path)
                        || "/api/status".equals(path);
            }
            if ("POST".equals(upperMethod)) {
                return "/api/pair/claim".equals(path);
            }
            return false;
        } catch (Exception e) {
            return false;
        }
    }

    static boolean isBoundPairingOrProbe(String method, String url, String base) {
        if (base == null || !isAllowedPairingOrProbeTargetUrl(base) || !url.startsWith(base + "/")) return false;
        URI parsed = URI.create(base);
        if (parsed.getRawQuery() != null || parsed.getRawFragment() != null
                || !parsed.equals(parsed.normalize()) || !isSameOrigin(base, url)) return false;
        // A center can live under a proxy prefix. Compare the suffix to the
        // same narrow allowlist and never pass a bearer for a pairing call.
        String suffix = url.substring(base.length());
        return isAllowedCrossOriginPairingOrProbe(method, normalizedOrigin(base) + suffix);
    }

    static boolean isBinaryContentType(String contentType) {
        if (contentType == null) return false;
        String base = contentType.split(";", 2)[0].trim().toLowerCase(Locale.ROOT);
        return base.startsWith("audio/") || "application/octet-stream".equals(base);
    }

    static boolean isLocalRecordingStatus(String mode, String runtime, String method, String url) {
        return MODE_LOCAL.equals(mode) && MemoBatonHostService.RUNTIME_RUST.equals(runtime)
                && "GET".equals(method) && (LOOPBACK_URL + "/api/recordings/status").equals(url);
    }

    static boolean isLocalSampleText(String mode, String runtime, String method, String url) {
        return MODE_LOCAL.equals(mode) && MemoBatonHostService.RUNTIME_RUST.equals(runtime)
                && "GET".equals(method) && (LOOPBACK_URL + "/api/recordings/voice-sample").equals(url);
    }

    static String normalizedOrigin(String urlStr) {
        if (urlStr == null || urlStr.trim().isEmpty()) return null;
        try {
            URI uri = URI.create(urlStr.trim());
            String scheme = uri.getScheme();
            String host = uri.getHost();
            if (scheme == null || host == null || uri.getUserInfo() != null) return null;
            String lowerScheme = scheme.toLowerCase(Locale.ROOT);
            if (!"http".equals(lowerScheme) && !"https".equals(lowerScheme)) return null;
            int port = uri.getPort();
            int effectivePort = port >= 0 ? port : ("https".equals(lowerScheme) ? 443 : 80);
            return lowerScheme + "://" + host.toLowerCase(Locale.ROOT) + ":" + effectivePort;
        } catch (Exception e) {
            return null;
        }
    }

    static boolean isSameOrigin(String baseUrl, String candidateUrl) {
        String baseOrigin = normalizedOrigin(baseUrl);
        String candidateOrigin = normalizedOrigin(candidateUrl);
        return baseOrigin != null && baseOrigin.equals(candidateOrigin);
    }

    private void requestRuntimePermissions() {
        List<String> needed = new ArrayList<>();
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            needed.add(Manifest.permission.RECORD_AUDIO);
            prefs.edit().putBoolean(PREF_MIC_REQUESTED, true).apply();
        }
        if (Build.VERSION.SDK_INT >= 33 && !prefs.getBoolean(PREF_NOTIFICATIONS_REQUESTED, false)
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            needed.add(Manifest.permission.POST_NOTIFICATIONS);
            prefs.edit().putBoolean(PREF_NOTIFICATIONS_REQUESTED, true).apply();
        }
        if (!needed.isEmpty()) {
            requestPermissions(needed.toArray(new String[0]), 11);
        }
    }

    private String currentMicPermissionState() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            return "granted";
        }
        boolean requested = prefs.getBoolean(PREF_MIC_REQUESTED, false);
        if (requested && !shouldShowRequestPermissionRationale(Manifest.permission.RECORD_AUDIO)) {
            return "denied";
        }
        return "prompt";
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if ((requestCode == 11 || requestCode == 12) && Build.VERSION.SDK_INT >= 33
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) {
            MemoBatonHostService.refreshNotification();
        }
        if (requestCode == 12) {
            showNotificationHintIfBlocked();
        } else if (requestCode == 11) {
            microphoneResultPending = true;
            deliverMicrophoneResult();
        }
    }

    // A permission dialog may pause the Activity. Never start a microphone while paused.
    private void deliverMicrophoneResult() {
        if (activityResumed && microphoneResultPending) {
            microphoneResultPending = false;
            notifyMobileStateChanged("permission");
        }
    }

    private void sendServiceAction(String action) {
        Intent intent = new Intent(this, MemoBatonHostService.class).setAction(action);
        if (MemoBatonHostService.ACTION_RECORD_START.equals(action)
                || MemoBatonHostService.ACTION_RECORD_RESUME.equals(action)
                || MemoBatonHostService.ACTION_START.equals(action)) {
            startForegroundService(intent);
        } else {
            startService(intent);
        }
    }

    private JSONArray advertisedUrlsJson() {
        String raw = prefs.getString(MemoBatonHostService.PREF_ADVERTISED_URLS, "[]");
        try {
            return new JSONArray(raw);
        } catch (Exception e) {
            return new JSONArray();
        }
    }

    private static String normalizeMode(String value) {
        return MODE_LOCAL.equals(value) ? MODE_LOCAL : MODE_REMOTE;
    }

    private String activeMode() {
        return normalizeMode(prefs.getString(PREF_MODE, MODE_LOCAL));
    }

    private String activeTargetUrl(String targetMode) {
        if (MODE_LOCAL.equals(targetMode)) {
            return LOOPBACK_URL;
        }
        return prefs.getString(PREF_REMOTE_URL, "").trim().replaceAll("/+$", "");
    }

    private void startHostService() {
        sendServiceAction(MemoBatonHostService.ACTION_START);
        if (!activityResumed) return;
        // Hosting alone needs notification visibility, never microphone access.
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
                && !prefs.getBoolean(PREF_NOTIFICATIONS_REQUESTED, false)) {
            prefs.edit().putBoolean(PREF_NOTIFICATIONS_REQUESTED, true).apply();
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 12);
        } else {
            showNotificationHintIfBlocked();
        }
    }

    private void showNotificationHintIfBlocked() {
        NotificationManager manager = getSystemService(NotificationManager.class);
        NotificationChannel channel = manager.getNotificationChannel(MemoBatonHostService.CHANNEL);
        if (!manager.areNotificationsEnabled()
                || (channel != null && channel.getImportance() == NotificationManager.IMPORTANCE_NONE)) {
            Toast.makeText(this, NativeStrings.get(this, R.string.notifications_off,
                    NativeStrings.get(this, R.string.app_name)), Toast.LENGTH_LONG).show();
        }
    }

    private void stopHostService() {
        Intent intent = new Intent(this, MemoBatonHostService.class).setAction(MemoBatonHostService.ACTION_STOP_HOST);
        startService(intent);
    }

    @Override
    protected void onResume() {
        super.onResume();
        activityResumed = true;
        web.onResume();
        deliverMicrophoneResult();
        if (appUpdater != null) appUpdater.onResumeCheckPermission();
        notifyMobileStateChanged("resume");
        RecordingRetryJob.schedule(this);
    }

    private void syncLocalRustActiveInstanceId() {
        if (prefs == null
                || !MODE_LOCAL.equals(activeMode())) {
            return;
        }
        String rustInst = MemoBatonHostService.getRustInstanceId(MainActivity.this);
        if (rustInst.isEmpty()) return;
        String currentActiveInst = prefs.getString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, "");
        if (currentActiveInst == null || currentActiveInst.trim().isEmpty()) {
            prefs.edit().putString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, rustInst).apply();
        }
    }

    private void notifyMobileStateChanged(String reason) {
        if (web == null || !webPageLoaded || !isMobileOriginContext()) {
            return;
        }
        String qReason = JSONObject.quote(reason == null ? "" : reason);
        String js = "(function(r){"
                + "window.dispatchEvent(new CustomEvent('memobaton:native-state',{detail:{reason:r}}));"
                + "})(" + qReason + ");";
        web.evaluateJavascript(js, null);
    }

    @Override
    protected void onPause() {
        activityResumed = false;
        sample.background();
        web.onPause();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        rulePicker.cancel();
        activityResumed = false;
        currentMainFrameUrl = "";
        webPageLoaded = false;
        sample.close();
        web.removeJavascriptInterface("memobatonAndroid");
        ((FrameLayout) web.getParent()).removeView(web);
        web.destroy();
        if (prefs != null) {
            prefs.unregisterOnSharedPreferenceChangeListener(prefListener);
        }
        io.shutdownNow();
        super.onDestroy();
    }

    private boolean isMobileOriginContext() {
        String url = currentMainFrameUrl;
        return url != null && (url.equals(MOBILE_ORIGIN) || url.startsWith(MOBILE_ORIGIN + "/"));
    }

    private List<String> currentQueueBinding(RecordingQueue.Totals totals) {
        String id = prefs.getString(MemoBatonHostService.PREF_ACTIVE_TARGET_ID, "");
        if (!totals.byTarget.containsKey(id)) return null;
        String mode = activeMode();
        boolean local = MODE_LOCAL.equals(mode);
        TargetPrefsStore.TargetDescriptor target = new TargetPrefsStore.TargetDescriptor(
                id, mode, local ? MemoBatonHostService.RUNTIME_RUST : MODE_REMOTE, activeTargetUrl(mode),
                local ? MemoBatonHostService.getRustInstanceId(this)
                        : prefs.getString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, ""));
        return RecordingQueue.binding(target, SecureTokenStore.credentialId(
                MemoBatonHostService.recordingTokenForTarget(this, target)));
    }

    private String buildStateJson() {
        try {
            JSONObject value = new JSONObject();
            File filesDir = getFilesDir();
            value.put("data_dir", filesDir.getAbsolutePath());
            value.put("webview", prefs.getBoolean("webview_started", false));
            String currentMode = activeMode();
            String activeTargetId = prefs.getString(MemoBatonHostService.PREF_ACTIVE_TARGET_ID, "");
            String instanceId = "";
            if (MODE_LOCAL.equals(currentMode)) {
                instanceId = MemoBatonHostService.getRustInstanceId(MainActivity.this);
            } else if (MODE_REMOTE.equals(currentMode)) {
                instanceId = prefs.getString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, "");
            }
            value.put("mode", currentMode);
            value.put("active_target", currentMode);
            value.put("active_target_id", activeTargetId == null ? "" : activeTargetId);
            value.put("instance_id", instanceId == null ? "" : instanceId);
            value.put("loopback_url", LOOPBACK_URL);
            value.put("backend", activeTargetUrl(currentMode));
            value.put("local_runtime", MemoBatonHostService.RUNTIME_RUST);
            value.put("local_auth_ready", MemoBatonHostService.isCoreRunning()
                    && MemoBatonHostService.isLocalAuthReady(MainActivity.this, MemoBatonHostService.RUNTIME_RUST));
            value.put("local_host_running", MemoBatonHostService.isCoreRunning());
            value.put("local_host_runtime", MemoBatonHostService.activeCoreRuntime());
            value.put("local_host_error", MemoBatonHostService.lastHostError());
            value.put("rust_server_available", MemoBatonHostService.isRustServerAvailable(MainActivity.this));
            RecordingQueue.Totals totals = RecordingQueue.totals(ContinuousRecorder.queueDir(filesDir));
            int queuedCount = totals.count;
            long queuedBytes = totals.bytes;
            long queuedDurationSeconds = queuedBytes / RecordingQueue.BYTES_PER_SECOND;
            value.put("recording_queue_count", queuedCount);
            value.put("recording_queue_targets", new JSONObject(totals.byTarget));
            List<String> binding = currentQueueBinding(totals);
            value.put("recording_queue_current", totals.countFor(binding));
            value.put("recording_uploading", RecordingQueue.uploadingFor(binding));
            value.put("recording_retry", RecordingRetryJob.needsOriginalGrant(totals)
                    ? NativeStrings.get(this, R.string.retry_pair)
                    : RecordingRetryJob.progress(activeTargetId, instanceId));
            value.put("recording_queue_bytes", queuedBytes);
            value.put("recording_queue_duration_seconds", queuedDurationSeconds);
            value.put("recording_queue_max_duration_seconds", ContinuousRecorder.QUEUE_MAX_DURATION_SECONDS);
            value.put("recording_queue_limit", ContinuousRecorder.QUEUE_MAX_FILES);
            value.put("recording_queue_bytes_limit", ContinuousRecorder.QUEUE_MAX_BYTES);
            value.put("recording_state", MemoBatonHostService.liveRecordingState());
            ContinuousRecorder.Snapshot capture = MemoBatonHostService.activeRecording();
            if (capture != null) {
                value.put("recording_target_id", capture.targetId);
                value.put("recording_target_url", capture.targetUrl);
            }
            value.put("recording_clips", prefs.getInt(MemoBatonHostService.PREF_RECORDING_CLIPS, 0));
            value.put("recording_queued", queuedCount);
            value.put("recording_evicted", prefs.getInt(MemoBatonHostService.PREF_RECORDING_EVICTED, 0));
            value.put("recording_disk_evicted", prefs.getInt(MemoBatonHostService.PREF_RECORDING_DISK_EVICTED, 0));
            value.put("recording_error", prefs.getString(MemoBatonHostService.PREF_RECORDING_ERROR, ""));
            value.put("external_access", MODE_LOCAL.equals(currentMode)
                    && prefs.getBoolean(MemoBatonHostService.PREF_EXTERNAL_ACCESS, false));
            value.put("advertised_urls", MODE_LOCAL.equals(currentMode)
                    ? advertisedUrlsJson()
                    : new JSONArray());
            value.put("low_power", prefs.getBoolean(MemoBatonHostService.PREF_LOW_POWER, false));
            value.put("battery_pct", prefs.getInt(MemoBatonHostService.PREF_BATTERY_PCT, -1));
            value.put("recording_elapsed_ms", MemoBatonHostService.recordingElapsedMs());
            value.put("recording_silenced", MemoBatonHostService.recordingSilenced());
            value.put("tailscale_state", prefs.getString(
                    TailscaleBridge.PREF_TAILSCALE_STATE, TailscaleBridge.STATE_OFF));
            value.put("tailscale_url", TailscaleBridge.liveUrl(MainActivity.this));
            return value.toString();
        } catch (Exception e) {
            return "{}";
        }
    }

    private static String proxyErrorJson(int status, String code, String message) {
        try {
            JSONObject out = new JSONObject();
            out.put("status", status);
            JSONObject headers = new JSONObject();
            headers.put("content-type", "application/json");
            if ("instance_changed".equals(code)) headers.put("x-memobaton-error", "instance_mismatch");
            out.put("headers", headers);
            JSONObject errBody = new JSONObject();
            errBody.put("code", code);
            errBody.put("error", message);
            out.put("body", errBody.toString());
            out.put("error", code);
            return out.toString();
        } catch (Exception e) {
            return "{\"status\":0,\"headers\":{},\"body\":\"\",\"error\":\"proxy_error\"}";
        }
    }

    static int proxyResponseLimit(String path) {
        return path.matches(".*/api/recordings/[0-9]+/audio") ? 512 * 1024 : MAX_PROXY_RESPONSE_BYTES;
    }

    static byte[] readLimited(InputStream in, int maxBytes) throws IOException {
        if (in == null) return new byte[0];
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[8192];
        int total = 0;
        int read;
        while ((read = in.read(buf)) >= 0) {
            if (read == 0) continue;
            if (read > maxBytes - total) throw new java.io.EOFException();
            out.write(buf, 0, read);
            total += read;
        }
        return out.toByteArray();
    }

    static boolean isLocalRustTarget(String cleanId, TargetPrefsStore.TargetDescriptor target) {
        if (target == null) return "local-rust".equals(cleanId) || "local".equals(cleanId);
        return MODE_LOCAL.equals(target.mode) && MemoBatonHostService.RUNTIME_RUST.equals(target.runtime);
    }

    private void applyBarColor(int color) {
        root.setBackgroundColor(color);
        boolean light = ColorUtils.calculateLuminance(color) > 0.179;
        WindowInsetsControllerCompat bars = WindowCompat.getInsetsController(getWindow(), root);
        bars.setAppearanceLightStatusBars(light);
        bars.setAppearanceLightNavigationBars(light);
    }

    static boolean canOpenBackgroundSettings(boolean trusted, boolean resumed, String mode, String page) {
        return trusted && resumed && MODE_LOCAL.equals(mode) && ("app".equals(page) || "battery".equals(page));
    }

    private final class Bridge {
        @JavascriptInterface
        public String getSystemLanguage() {
            return isMobileOriginContext() ? NativeStrings.systemLanguage() : "";
        }

        @JavascriptInterface
        public void setStatusBarColor(String color) {
            if (!isMobileOriginContext() || color == null || !color.matches("#[0-9a-fA-F]{6}")) return;
            runOnUiThread(() -> {
                if (isMobileOriginContext()) applyBarColor(Color.parseColor(color));
            });
        }

        @JavascriptInterface
        public void openBackgroundSettings(String page) {
            if (!canOpenBackgroundSettings(isMobileOriginContext(), activityResumed, activeMode(), page)) return;
            runOnUiThread(() -> {
                if (!canOpenBackgroundSettings(isMobileOriginContext(), activityResumed, activeMode(), page)) return;
                boolean battery = "battery".equals(page);
                Intent intent = battery ? new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
                        : new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                                Uri.fromParts("package", getPackageName(), null));
                try {
                    startActivity(intent);
                } catch (android.content.ActivityNotFoundException | SecurityException unavailable) {
                    String hint = NativeStrings.get(MainActivity.this,
                            battery ? R.string.manual_battery : R.string.manual_app,
                            NativeStrings.get(MainActivity.this, R.string.app_name));
                    Toast.makeText(MainActivity.this, hint, Toast.LENGTH_LONG).show();
                }
            });
        }

        @JavascriptInterface
        public String getNetworkState() {
            if (!isMobileOriginContext() || !MODE_LOCAL.equals(activeMode())) return "{}";
            return MemoBatonHostService.networkCommand(null, null);
        }

        @JavascriptInterface
        public String setNetwork(String action, String instanceId) {
            if (!isMobileOriginContext() || !activityResumed || !MODE_LOCAL.equals(activeMode())
                    || action == null || instanceId == null) return "{}";
            return MemoBatonHostService.networkCommand(action, instanceId);
        }

        @JavascriptInterface
        public void scanPairing() {
            if (!isMobileOriginContext() || !activityResumed) return;
            runOnUiThread(() -> {
                if (!activityResumed || !isMobileOriginContext()) return;
                Intent scanner = new Intent(MainActivity.this, CaptureActivity.class)
                        .setAction(Scan.ACTION)
                        .putExtra(Scan.MODE, Scan.QR_CODE_MODE)
                        .putExtra(Scan.PROMPT_MESSAGE, NativeStrings.get(MainActivity.this, R.string.scan_prompt))
                        .putExtra(Scan.ORIENTATION_LOCKED, false)
                        .putExtra(Scan.SHOW_MISSING_CAMERA_PERMISSION_DIALOG, false)
                        .putExtra(Scan.BARCODE_IMAGE_ENABLED, false)
                        .putExtra(Scan.BEEP_ENABLED, false);
                try {
                    startActivityForResult(scanner, SCAN_PAIRING);
                } catch (RuntimeException failure) {
                    scanError(NativeStrings.get(MainActivity.this, R.string.camera_failed));
                }
            });
        }

        @JavascriptInterface
        public String voiceSample(String action, String targetId, String instanceId) {
            if (!isMobileOriginContext()) return "";
            return sample.command(action, targetId, instanceId, activityResumed);
        }

        @JavascriptInterface
        public String loadTargetsConfig() {
            if (!isMobileOriginContext()) return "";
            return TargetPrefsStore.load(MainActivity.this);
        }

        @JavascriptInterface
        public String saveTargetsConfig(String configJson) {
            if (!isMobileOriginContext()) return "";
            try {
                return TargetPrefsStore.save(MainActivity.this, configJson);
            } catch (IllegalArgumentException e) {
                Log.w("MemoBatonTargets", "rejected invalid targets config: " + e.getMessage());
                return "";
            }
        }

        @JavascriptInterface
        public String getTargetToken(String targetId) {
            if (!isMobileOriginContext()) return "";
            String cleanId = targetId == null ? "" : targetId.trim();
            if (cleanId.isEmpty()) return "";
            TargetPrefsStore.TargetDescriptor target =
                    TargetPrefsStore.findTarget(TargetPrefsStore.load(MainActivity.this), cleanId);
            if (isLocalRustTarget(cleanId, target)) {
                String tok = MemoBatonHostService.getRustLocalConsoleToken(MainActivity.this);
                if (tok.isEmpty()
                        && MemoBatonHostService.isCoreRunning()
                        && MemoBatonHostService.RUNTIME_RUST.equals(MemoBatonHostService.activeCoreRuntime())) {
                    MemoBatonHostService.ensureLocalRustPairingTokens(MainActivity.this);
                    tok = MemoBatonHostService.getRustLocalConsoleToken(MainActivity.this);
                }
                return tok;
            }
            return SecureTokenStore.get(MainActivity.this).getRemote(target);
        }

        @JavascriptInterface
        public String setTargetToken(String targetId, String authToken) {
            if (!isMobileOriginContext()) return "";
            String cleanId = targetId == null ? "" : targetId.trim();
            if (cleanId.isEmpty()) return "";
            if (authToken == null || authToken.trim().isEmpty()) return clearTargetToken(cleanId);
            TargetPrefsStore.TargetDescriptor target =
                    TargetPrefsStore.findTarget(TargetPrefsStore.load(MainActivity.this), cleanId);
            if (target == null || !MODE_REMOTE.equals(target.mode) || target.baseUrl.isEmpty()) return "";
            if (target.instanceId.isEmpty()) {
                try {
                    String observed = RecordingEndpoint.instance(target.baseUrl);
                    target = TargetPrefsStore.bindInstance(MainActivity.this, target, observed);
                } catch (IOException e) {
                    return "";
                }
            }
            if (!SecureTokenStore.get(MainActivity.this).putRemote(target, authToken)) return "";
            RecordingRetryJob.clearProgress();
            return "ok";
        }

        @JavascriptInterface
        public String clearTargetToken(String targetId) {
            if (!isMobileOriginContext()) return "";
            String cleanId = targetId == null ? "" : targetId.trim();
            if (cleanId.isEmpty()) return "";
            SecureTokenStore.get(MainActivity.this).clearRemote(cleanId);
            return "ok";
        }

        @JavascriptInterface
        public String getState() {
            return isMobileOriginContext() ? buildStateJson() : "{}";
        }

        @JavascriptInterface
        public String checkMicPermission() {
            return isMobileOriginContext() ? currentMicPermissionState() : "denied";
        }

        @JavascriptInterface
        public String requestMicPermission() {
            if (!isMobileOriginContext() || !activityResumed) return "denied";
            if ("granted".equals(currentMicPermissionState())) return "granted";
            runOnUiThread(MainActivity.this::requestRuntimePermissions);
            return "pending";
        }

        @JavascriptInterface
        public String startRecording() {
            if (!isMobileOriginContext()) return "{}";
            if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                runOnUiThread(() -> {
                    requestRuntimePermissions();
                });
                return buildStateJson();
            }
            if (!activityResumed || sample.isUsingMic()) return buildStateJson();
            String recState = MemoBatonHostService.liveRecordingState();
            String action = (ContinuousRecorder.STATE_PAUSED.equals(recState)
                    || ContinuousRecorder.STATE_INTERRUPTED.equals(recState))
                    ? MemoBatonHostService.ACTION_RECORD_RESUME
                    : MemoBatonHostService.ACTION_RECORD_START;
            runOnUiThread(() -> sendServiceAction(action));
            return buildStateJson();
        }

        @JavascriptInterface
        public String pauseRecording() {
            if (!isMobileOriginContext()) return "{}";
            runOnUiThread(() -> sendServiceAction(MemoBatonHostService.ACTION_RECORD_PAUSE));
            return buildStateJson();
        }

        @JavascriptInterface
        public String resumeRecording() {
            if (!isMobileOriginContext()) return "{}";
            if (activityResumed && !sample.isUsingMic()) runOnUiThread(() -> sendServiceAction(MemoBatonHostService.ACTION_RECORD_RESUME));
            return buildStateJson();
        }

        @JavascriptInterface
        public String stopRecording() {
            if (!isMobileOriginContext()) return "{}";
            runOnUiThread(() -> sendServiceAction(MemoBatonHostService.ACTION_RECORD_STOP));
            return buildStateJson();
        }

        @JavascriptInterface
        public String pendingRecordings() {
            if (!isMobileOriginContext() || !webPageLoaded) return "";
            try {
                File dir = ContinuousRecorder.queueDir(getFilesDir());
                JSONArray result = new JSONArray();
                for (RecordingQueue.Clip clip : RecordingQueue.pending(dir, currentQueueBinding(RecordingQueue.totals(dir)))) {
                    result.put(new JSONObject().put("handle", clip.handle).put("time", clip.time)
                            .put("target", clip.target).put("group", clip.group)
                            .put("current", clip.current).put("busy", clip.busy));
                }
                return result.toString();
            } catch (Exception unavailable) {
                return "";
            }
        }

        @JavascriptInterface
        public boolean discardPendingRecording(String handle) {
            if (!activityResumed || !webPageLoaded || !isMobileOriginContext()) return false;
            try {
                return RecordingQueue.discard(ContinuousRecorder.queueDir(getFilesDir()), handle);
            } catch (IOException unavailable) {
                return false;
            }
        }

        @JavascriptInterface
        public String triggerQueueDrain() {
            if (!isMobileOriginContext()) return "{}";
            MemoBatonHostService.triggerQueueDrainNow(MainActivity.this);
            return buildStateJson();
        }

        @JavascriptInterface
        public String startLocalHost() {
            if (!isMobileOriginContext()) return "{}";
            runOnUiThread(() -> {
                if (MODE_LOCAL.equals(activeMode())) startHostService();
            });
            return buildStateJson();
        }

        @JavascriptInterface
        public String stopLocalHost() {
            if (!isMobileOriginContext()) return "{}";
            runOnUiThread(() -> {
                stopHostService();
            });
            return buildStateJson();
        }

        @JavascriptInterface
        public String setLocalRuntime(String runtime) {
            // Preserve the bridge signature for older clients. The local host is always Rust.
            return isMobileOriginContext() ? buildStateJson() : "{}";
        }

        @JavascriptInterface
        public String setActiveTargetV2(
                String targetId,
                String targetMode,
                String runtime,
                String baseUrl,
                String instanceId,
                String authToken
        ) {
            if (!isMobileOriginContext()) return "{}";
            String cleanTargetId = targetId == null ? "" : targetId.trim();
            String normalizedMode = normalizeMode(targetMode);
            String cleanBase = baseUrl == null ? "" : baseUrl.trim().replaceAll("/+$", "");
            String cleanInstanceId = instanceId == null ? "" : instanceId.trim();

            SharedPreferences.Editor ed = prefs.edit()
                    .putString(PREF_MODE, normalizedMode)
                    .putString(PREF_LOOPBACK_URL, LOOPBACK_URL)
                    .putString(MemoBatonHostService.PREF_ACTIVE_TARGET_ID, cleanTargetId);

            if (MODE_REMOTE.equals(normalizedMode)) {
                ed.putString(PREF_REMOTE_URL, TargetPrefsStore.normalizeBaseUrl(cleanBase));
                ed.putString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, cleanInstanceId);
                // Switching targets never enrolls or restores a credential.
            } else {
                String rustInst = cleanInstanceId.isEmpty()
                        ? MemoBatonHostService.getRustInstanceId(MainActivity.this)
                        : cleanInstanceId;
                ed.putString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, rustInst);
            }
            boolean modeChanged = !normalizedMode.equals(activeMode());
            boolean leavingLocal = modeChanged && MODE_REMOTE.equals(normalizedMode);
            boolean reconnect = MODE_REMOTE.equals(normalizedMode) && !cleanInstanceId.isEmpty()
                    && (!cleanTargetId.equals(prefs.getString(MemoBatonHostService.PREF_ACTIVE_TARGET_ID, ""))
                    || !cleanInstanceId.equals(prefs.getString(MemoBatonHostService.PREF_ACTIVE_INSTANCE_ID, "")));
            ed.commit();
            sample.targetChanged(cleanTargetId, cleanInstanceId);
            if (modeChanged || reconnect) {
                RecordingRetryJob.schedule(MainActivity.this);
            }
            if (leavingLocal) {
                runOnUiThread(() -> {
                    if (MODE_REMOTE.equals(activeMode()) && MemoBatonHostService.hasActiveService()) stopHostService();
                });
            }
            return buildStateJson();
        }

        @JavascriptInterface
        public String getAppUpdateState() {
            if (!isMobileOriginContext()) return "{}";
            return appUpdater == null ? "{}" : appUpdater.getStateJson();
        }

        @JavascriptInterface
        public void checkAppUpdate() {
            if (!isMobileOriginContext() || appUpdater == null) return;
            io.execute(() -> appUpdater.checkUpdate());
        }

        @JavascriptInterface
        public void installAppUpdate() {
            if (!isMobileOriginContext() || appUpdater == null) return;
            io.execute(() -> appUpdater.installUpdate(MemoBatonHostService::isRecorderSessionActive));
        }

        @JavascriptInterface
        public String setActiveTarget(String targetMode, String baseUrl, String authToken) {
            if (!isMobileOriginContext()) return "{}";
            String normalizedMode = normalizeMode(targetMode);
            String runtime = MODE_LOCAL.equals(normalizedMode) ? MemoBatonHostService.RUNTIME_RUST : MODE_REMOTE;
            return setActiveTargetV2("", normalizedMode, runtime, baseUrl, "", authToken);
        }

        @JavascriptInterface
        public void proxyRequestAsync(String id, String requestJson) {
            if (!isMobileOriginContext() || id == null || !id.matches("[a-zA-Z0-9_-]{1,80}")) return;
            io.execute(() -> {
                String response = proxyRequest(requestJson);
                String js = "window.dispatchEvent(new CustomEvent('memobaton:proxy',{detail:{id:"
                        + JSONObject.quote(id) + ",result:" + JSONObject.quote(response) + "}}))";
                runOnUiThread(() -> {
                    if (isMobileOriginContext() && !isDestroyed()) web.evaluateJavascript(js, null);
                });
            });
        }

        private String proxyRequest(String requestJson) {
            if (!isMobileOriginContext()) {
                return proxyErrorJson(403, "untrusted_context", NativeStrings.get(MainActivity.this, R.string.proxy_context));
            }
            if (requestJson == null || requestJson.trim().isEmpty()) {
                return proxyErrorJson(400, "invalid_request", NativeStrings.get(MainActivity.this, R.string.proxy_empty));
            }
            HttpURLConnection conn = null;
            try {
                JSONObject req = new JSONObject(requestJson);
                String activeTargetMode = activeMode();
                String allowedBase = activeTargetUrl(activeTargetMode);

                String pathOrUrl = req.optString("url", "");
                if (pathOrUrl.isEmpty()) {
                    pathOrUrl = req.optString("path", "/");
                }
                String method = req.optString("method", "GET").toUpperCase(Locale.ROOT);
                String targetUrl;
                if (pathOrUrl.startsWith("http://") || pathOrUrl.startsWith("https://")) {
                    targetUrl = pathOrUrl;
                } else {
                    if (allowedBase.isEmpty() || normalizedOrigin(allowedBase) == null) {
                        return proxyErrorJson(0, "no_target_configured", NativeStrings.get(MainActivity.this, R.string.proxy_target));
                    }
                    targetUrl = allowedBase + (pathOrUrl.startsWith("/") ? pathOrUrl : "/" + pathOrUrl);
                }

                String boundBase = req.optString("boundBaseUrl", "");
                boolean anonymousAllowed = isBoundPairingOrProbe(method, targetUrl, boundBase);
                boolean pairing = anonymousAllowed && targetUrl.startsWith(boundBase + "/api/pair/");
                boolean sameOrigin = !pairing && !allowedBase.isEmpty()
                        && allowedBase.equals(boundBase) && isSameOrigin(allowedBase, targetUrl);
                boolean crossOriginPairingOrProbe = !sameOrigin && anonymousAllowed;
                if ((!sameOrigin && !crossOriginPairingOrProbe)
                        || !isAllowedPairingOrProbeTargetUrl(targetUrl)) {
                    return proxyErrorJson(403, "cross_origin_blocked", NativeStrings.get(MainActivity.this, R.string.proxy_origin));
                }

                TargetPrefsStore.TargetDescriptor active = null;
                String localRuntime = MemoBatonHostService.RUNTIME_RUST;
                String localInstance = "";
                boolean recorderStatus = false;
                String expectedInstanceId = "";
                if (sameOrigin) {
                    active = TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(MainActivity.this));
                    if (MODE_REMOTE.equals(activeTargetMode) && (active == null || !MODE_REMOTE.equals(active.mode)
                            || !allowedBase.equals(active.baseUrl) || !targetUrl.startsWith(allowedBase + "/"))) {
                        return proxyErrorJson(403, "target_changed", NativeStrings.get(MainActivity.this, R.string.proxy_remote));
                    }
                    if (MODE_REMOTE.equals(activeTargetMode) && active.instanceId.isEmpty()
                            && !("GET".equals(method) && (targetUrl.equals(allowedBase + "/api/status")
                                || targetUrl.equals(allowedBase + "/api/instance")))) {
                        return proxyErrorJson(403, "instance_unknown", NativeStrings.get(MainActivity.this, R.string.proxy_confirm));
                    }
                    recorderStatus = isLocalRecordingStatus(activeTargetMode, localRuntime, method, targetUrl)
                            || isLocalSampleText(activeTargetMode, localRuntime, method, targetUrl);
                    String liveInstance = RecordingEndpoint.cachedInstance(allowedBase);
                    if (MODE_REMOTE.equals(activeTargetMode) && !active.instanceId.isEmpty()) {
                        if (!active.instanceId.equals(liveInstance)) {
                            RecordingEndpoint.clearCachedInstance(allowedBase);
                            return proxyErrorJson(409, "instance_changed", NativeStrings.get(MainActivity.this, R.string.proxy_instance));
                        }
                        expectedInstanceId = active.instanceId;
                    }
                    localInstance = MemoBatonHostService.getRustInstanceId(MainActivity.this);
                    if (MODE_LOCAL.equals(activeTargetMode)) {
                        if (!localInstance.equals(liveInstance)) {
                            RecordingEndpoint.clearCachedInstance(allowedBase);
                            return proxyErrorJson(409, "instance_changed", NativeStrings.get(MainActivity.this, R.string.proxy_local));
                        }
                        expectedInstanceId = localInstance;
                    }
                }

                URL target = new URL(targetUrl);
                String targetHost = target.getHost() == null ? "" : target.getHost();
                boolean isLoopbackTarget = "127.0.0.1".equals(targetHost) || "localhost".equalsIgnoreCase(targetHost) || "::1".equals(targetHost) || "[::1]".equals(targetHost);
                conn = (HttpURLConnection) (isLoopbackTarget
                        ? target.openConnection(java.net.Proxy.NO_PROXY)
                        : target.openConnection());
                conn.setUseCaches(false);
                conn.setInstanceFollowRedirects(false);
                conn.setRequestMethod(method);
                conn.setConnectTimeout(8000);
                conn.setReadTimeout(60000);

                if (sameOrigin && (!activeTargetMode.equals(activeMode())
                        || !allowedBase.equals(activeTargetUrl(activeTargetMode)))) {
                    return proxyErrorJson(403, "target_changed", NativeStrings.get(MainActivity.this, R.string.proxy_connection));
                }
                if (sameOrigin && !expectedInstanceId.isEmpty()) {
                    conn.setRequestProperty("X-MemoBaton-Instance-Id", expectedInstanceId);
                }
                if (recorderStatus) {
                    // Match native upload authorization. Keep this credential entirely inside the host.
                    String recorderToken = MemoBatonHostService.getRustLocalRecordingToken(MainActivity.this);
                    if (recorderToken.isEmpty() || !MODE_LOCAL.equals(activeMode())
                            || !localInstance.equals(MemoBatonHostService.getRustInstanceId(MainActivity.this))) {
                        return proxyErrorJson(403, "recorder_unavailable", NativeStrings.get(MainActivity.this, R.string.proxy_auth));
                    }
                    conn.setRequestProperty("Authorization", "Bearer " + recorderToken);
                }
                JSONObject reqHeaders = req.optJSONObject("headers");
                if (sameOrigin && MODE_REMOTE.equals(activeTargetMode)) {
                    TargetPrefsStore.TargetDescriptor latest =
                            TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(MainActivity.this));
                    if (latest == null || !latest.id.equals(active.id)
                            || !latest.instanceId.equals(active.instanceId) || !latest.baseUrl.equals(active.baseUrl)) {
                        return proxyErrorJson(403, "target_changed", NativeStrings.get(MainActivity.this, R.string.proxy_remote));
                    }
                }
                if (reqHeaders != null) {
                    Iterator<String> keys = reqHeaders.keys();
                    while (keys.hasNext()) {
                        String key = keys.next();
                        if (!isAllowedProxyHeader(key) || (recorderStatus && "authorization".equalsIgnoreCase(key))) continue;
                        if (sameOrigin && !expectedInstanceId.isEmpty() && "x-memobaton-instance-id".equalsIgnoreCase(key)) continue;
                        if (crossOriginPairingOrProbe && "authorization".equalsIgnoreCase(key)) continue;
                        String val = reqHeaders.optString(key, "");
                        if (val != null && !val.isEmpty()) {
                            if (sameOrigin && MODE_REMOTE.equals(activeTargetMode) && "authorization".equalsIgnoreCase(key)) {
                                String stored = SecureTokenStore.get(MainActivity.this).getRemote(active);
                                if (stored.isEmpty() || !val.equals("Bearer " + stored)) {
                                    return proxyErrorJson(403, "credential_changed", NativeStrings.get(MainActivity.this, R.string.proxy_credentials));
                                }
                            }
                            conn.setRequestProperty(key, val);
                        }
                    }
                }

                String bodyBase64 = req.has("bodyBase64") && !req.isNull("bodyBase64")
                        ? req.optString("bodyBase64", null)
                        : null;
                String bodyText = req.has("body") && !req.isNull("body")
                        ? req.optString("body", null)
                        : null;

                byte[] payload = null;
                if (bodyBase64 != null) {
                    payload = Base64.decode(bodyBase64, Base64.DEFAULT);
                } else if (bodyText != null) {
                    payload = bodyText.getBytes(StandardCharsets.UTF_8);
                }

                if (payload != null && !"GET".equals(method) && !"HEAD".equals(method)) {
                    conn.setDoOutput(true);
                    try (OutputStream out = conn.getOutputStream()) {
                        out.write(payload);
                    }
                }

                int statusCode = conn.getResponseCode();
                if (statusCode == 409 && sameOrigin) {
                    RecordingEndpoint.clearCachedInstance(allowedBase);
                }
                if (statusCode >= 300 && statusCode < 400) {
                    if (crossOriginPairingOrProbe) {
                        return proxyErrorJson(
                                403,
                                "redirect_blocked",
                                NativeStrings.get(MainActivity.this, R.string.proxy_redirect)
                        );
                    }
                    String location = conn.getHeaderField("Location");
                    if (location != null && !location.trim().isEmpty()) {
                        String resolvedLocation = new URL(new URL(targetUrl), location).toString();
                        if (!isSameOrigin(allowedBase, resolvedLocation)) {
                            return proxyErrorJson(
                                    403,
                                    "cross_origin_redirect_blocked",
                                    NativeStrings.get(MainActivity.this, R.string.proxy_cross_redirect)
                            );
                        }
                    }
                }

                InputStream respStream = statusCode >= 400 ? conn.getErrorStream() : conn.getInputStream();
                byte[] respBytes;
                try (InputStream stream = respStream) {
                    int limit = proxyResponseLimit(conn.getURL().getPath());
                    if (conn.getContentLengthLong() > limit) throw new java.io.EOFException();
                    respBytes = readLimited(stream, limit);
                } catch (java.io.EOFException tooLarge) {
                    if (conn != null) conn.disconnect();
                    return proxyErrorJson(413, "response_too_large", NativeStrings.get(MainActivity.this, R.string.too_large));
                }
                JSONObject respHeaders = new JSONObject();
                String respContentType = "";
                Map<String, List<String>> headerFields = conn.getHeaderFields();
                if (headerFields != null) {
                    for (Map.Entry<String, List<String>> entry : headerFields.entrySet()) {
                        String name = entry.getKey();
                        List<String> vals = entry.getValue();
                        if (name == null || vals == null || vals.isEmpty()) continue;
                        String joined = String.join(", ", vals);
                        String lowerName = name.toLowerCase(Locale.ROOT);
                        respHeaders.put(lowerName, joined);
                        if ("content-type".equals(lowerName)) {
                            respContentType = joined;
                        }
                    }
                }

                JSONObject result = new JSONObject();
                result.put("status", statusCode);
                result.put("headers", respHeaders);
                if (isBinaryContentType(respContentType)) {
                    result.put("bodyBase64", true);
                    result.put("body", Base64.encodeToString(respBytes, Base64.NO_WRAP));
                } else {
                    result.put("body", new String(respBytes, StandardCharsets.UTF_8));
                }
                return result.toString();
            } catch (java.net.SocketTimeoutException e) {
                if (conn != null) conn.disconnect();
                Log.w("MemoBatonProxy", "proxyRequest timed out");
                return proxyErrorJson(504, "request_timeout", NativeStrings.get(MainActivity.this, R.string.network_failed));
            } catch (Exception e) {
                if (conn != null) conn.disconnect();
                Log.w("MemoBatonProxy", "proxyRequest failed: " + e.getClass().getSimpleName());
                return proxyErrorJson(0, "network_error", NativeStrings.get(MainActivity.this, R.string.network_failed));
            }
        }
    }
}
