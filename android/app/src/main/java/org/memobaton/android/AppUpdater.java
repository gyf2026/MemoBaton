package org.memobaton.android;

import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.provider.Settings;
import androidx.core.content.FileProvider;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.Locale;

/**
 * In-app signed APK updater for self-distributed Android builds.
 * Reuses the bundled Rust binary's `verify-update-manifest` Ed25519 verifier
 * and hands off to the Android system package installer (never prompts uninstall).
 */
public final class AppUpdater {
    static final String OFFICIAL_MANIFEST_URL =
            "https://github.com/gyf2026/MemoBaton/releases/latest/download/update-manifest.json";
    static final String OFFICIAL_DOWNLOAD_PREFIX =
            "https://github.com/gyf2026/MemoBaton/releases/download/";
    private static final int MAX_MANIFEST_BYTES = 256 * 1024;
    private static final int MAX_APK_BYTES = 300 * 1024 * 1024;

    private final Context context;
    private final Runnable onStateChanged;
    private String status = "idle";
    private String error = "";
    private String availableVersion = "";
    private int availableVersionCode = 0;
    private String availableTag = "";
    private String availableFile = "";
    private String availableSha256 = "";
    private long sizeBytes = 0;
    private boolean waitingRecordingStop = false;
    private boolean pendingPermissionInstall = false;
    private File preparedApk = null;

    public AppUpdater(Context context, Runnable onStateChanged) {
        this.context = context.getApplicationContext();
        this.onStateChanged = onStateChanged;
    }

    public static final class AndroidCandidate {
        public final String version;
        public final int versionCode;
        public final String tag;
        public final String file;
        public final String sha256;
        public final long sizeBytes;

        AndroidCandidate(String version, int versionCode, String tag, String file, String sha256, long sizeBytes) {
            this.version = version;
            this.versionCode = versionCode;
            this.tag = tag;
            this.file = file;
            this.sha256 = sha256;
            this.sizeBytes = sizeBytes;
        }
    }

    static boolean isSignedApkFilename(String name) {
        return name != null
                && !name.isEmpty()
                && !name.contains("/")
                && !name.contains("\\")
                && !name.contains("..")
                && name.endsWith("-signed.apk");
    }

    static boolean isValidSha256(String sha) {
        if (sha == null || sha.length() != 64) return false;
        for (int i = 0; i < 64; i++) {
            char c = sha.charAt(i);
            boolean hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
            if (!hex) return false;
        }
        return true;
    }

    private static String extractJsonString(String json, String key) {
        String needle = "\"" + key + "\"";
        int idx = json.indexOf(needle);
        if (idx < 0) return "";
        int colon = json.indexOf(':', idx + needle.length());
        if (colon < 0) return "";
        int start = json.indexOf('"', colon + 1);
        if (start < 0) return "";
        int end = json.indexOf('"', start + 1);
        if (end < 0) return "";
        return json.substring(start + 1, end).trim();
    }

    private static long extractJsonLong(String json, String key) {
        String needle = "\"" + key + "\"";
        int idx = json.indexOf(needle);
        if (idx < 0) return 0L;
        int colon = json.indexOf(':', idx + needle.length());
        if (colon < 0) return 0L;
        int i = colon + 1;
        while (i < json.length() && Character.isWhitespace(json.charAt(i))) i++;
        int start = i;
        while (i < json.length() && Character.isDigit(json.charAt(i))) i++;
        if (i == start) return 0L;
        try {
            return Long.parseLong(json.substring(start, i));
        } catch (NumberFormatException e) {
            return 0L;
        }
    }

    private static String extractJsonObject(String json, String key) {
        String needle = "\"" + key + "\"";
        int idx = json.indexOf(needle);
        if (idx < 0) return null;
        int colon = json.indexOf(':', idx + needle.length());
        if (colon < 0) return null;
        int start = json.indexOf('{', colon + 1);
        if (start < 0) return null;
        int depth = 0;
        for (int i = start; i < json.length(); i++) {
            char c = json.charAt(i);
            if (c == '{') depth++;
            else if (c == '}') {
                depth--;
                if (depth == 0) return json.substring(start, i + 1);
            }
        }
        return null;
    }

    static AndroidCandidate selectAndroidUpdate(String manifestJson, int currentVersionCode) {
        if (manifestJson == null || manifestJson.isEmpty()) return null;
        try {
            String tag = extractJsonString(manifestJson, "tag");
            String targets = extractJsonObject(manifestJson, "targets");
            if (targets == null || tag.isEmpty()) return null;
            String androidTarget = extractJsonObject(targets, "android-arm64");
            if (androidTarget == null) return null;
            String version = extractJsonString(androidTarget, "version");
            int versionCode = (int) extractJsonLong(androidTarget, "version_code");
            String file = extractJsonString(androidTarget, "file");
            String sha = extractJsonString(androidTarget, "sha256").toLowerCase(Locale.ROOT);
            long size = extractJsonLong(androidTarget, "size_bytes");
            if (version.isEmpty() || versionCode <= currentVersionCode) return null;
            if (!isSignedApkFilename(file) || !isValidSha256(sha)) return null;
            return new AndroidCandidate(version, versionCode, tag, file, sha, size);
        } catch (Exception e) {
            return null;
        }
    }

    static String sha256FileHex(File file) throws Exception {
        MessageDigest md = MessageDigest.getInstance("SHA-256");
        try (InputStream in = new FileInputStream(file)) {
            byte[] buf = new byte[16 * 1024];
            int n;
            while ((n = in.read(buf)) > 0) {
                md.update(buf, 0, n);
            }
        }
        byte[] digest = md.digest();
        StringBuilder sb = new StringBuilder(64);
        for (byte b : digest) {
            sb.append(String.format(Locale.ROOT, "%02x", b & 0xff));
        }
        return sb.toString();
    }

    static String nextInstallStatus(boolean recordingActive) {
        return recordingActive ? "waiting_recording_stop" : "ready_to_install";
    }

    static boolean shouldResumeAfterPermission(boolean pendingPermissionInstall, boolean canInstall, boolean hasApk) {
        return pendingPermissionInstall && canInstall && hasApk;
    }

    public synchronized String getStateJson() {
        try {
            JSONObject obj = new JSONObject();
            obj.put("status", status);
            obj.put("current_version", BuildConfig.VERSION_NAME);
            obj.put("current_version_code", BuildConfig.VERSION_CODE);
            obj.put("available_version", availableVersion);
            obj.put("available_version_code", availableVersionCode);
            obj.put("size_bytes", sizeBytes);
            obj.put("download_bytes", sizeBytes);
            obj.put("requires_restart", true);
            obj.put("waiting_recording_stop", waitingRecordingStop);
            obj.put("configured", BuildConfig.UPDATE_PUBLIC_KEY != null && BuildConfig.UPDATE_PUBLIC_KEY.length() == 64);
            obj.put("error", error);
            return obj.toString();
        } catch (Exception e) {
            return "{\"status\":\"error\",\"error\":\"state_error\"}";
        }
    }

    private void notifyChanged() {
        if (onStateChanged != null) onStateChanged.run();
    }

    public void checkUpdate() {
        String pubKey = BuildConfig.UPDATE_PUBLIC_KEY == null ? "" : BuildConfig.UPDATE_PUBLIC_KEY.trim();
        if (pubKey.length() != 64) {
            synchronized (this) {
                status = "error";
                error = "未配置更新签名公钥";
            }
            notifyChanged();
            return;
        }
        synchronized (this) {
            status = "checking";
            error = "";
        }
        notifyChanged();

        File tmpManifest = new File(context.getCacheDir(), "update-manifest.json.tmp");
        try {
            byte[] raw = downloadBytes(OFFICIAL_MANIFEST_URL, MAX_MANIFEST_BYTES);
            try (FileOutputStream out = new FileOutputStream(tmpManifest)) {
                out.write(raw);
            }
            String verifiedJson = runRustManifestVerifier(tmpManifest, pubKey);
            AndroidCandidate candidate = selectAndroidUpdate(verifiedJson, BuildConfig.VERSION_CODE);
            synchronized (this) {
                if (candidate == null) {
                    status = "up_to_date";
                    availableVersion = "";
                    availableVersionCode = 0;
                    availableTag = "";
                    availableFile = "";
                    availableSha256 = "";
                    sizeBytes = 0;
                } else {
                    status = "available";
                    availableVersion = candidate.version;
                    availableVersionCode = candidate.versionCode;
                    availableTag = candidate.tag;
                    availableFile = candidate.file;
                    availableSha256 = candidate.sha256;
                    sizeBytes = candidate.sizeBytes;
                }
                error = "";
            }
        } catch (Exception e) {
            synchronized (this) {
                status = "error";
                error = e.getMessage() == null ? "检查更新失败" : e.getMessage();
            }
        } finally {
            //noinspection ResultOfMethodCallIgnored
            tmpManifest.delete();
            notifyChanged();
        }
    }

    public void installUpdate(java.util.function.BooleanSupplier isRecordingActive) {
        String tag;
        String file;
        String expectedSha;
        synchronized (this) {
            if (availableTag.isEmpty() || availableFile.isEmpty() || !isValidSha256(availableSha256)) {
                status = "error";
                error = "请先检查更新";
                notifyChanged();
                return;
            }
            tag = availableTag;
            file = availableFile;
            expectedSha = availableSha256;
            status = "downloading";
            pendingPermissionInstall = false;
            error = "";
        }
        notifyChanged();

        try {
            File dir = new File(context.getCacheDir(), "updates");
            if (!dir.exists() && !dir.mkdirs()) {
                throw new IOException("无法创建更新缓存目录");
            }
            File target = new File(dir, file);
            downloadFile(OFFICIAL_DOWNLOAD_PREFIX + tag + "/" + file, target, MAX_APK_BYTES);
            String actualSha = sha256FileHex(target);
            if (!actualSha.equalsIgnoreCase(expectedSha)) {
                //noinspection ResultOfMethodCallIgnored
                target.delete();
                throw new IOException("安装包校验失败，已中止安装");
            }
            // Check live recording state RIGHT AFTER download completes (prevents both
            // interrupting a newly started recording and stalling on an already stopped one).
            boolean recordingNow = isRecordingActive != null && isRecordingActive.getAsBoolean();
            synchronized (this) {
                preparedApk = target;
                waitingRecordingStop = recordingNow;
                status = nextInstallStatus(recordingNow);
            }
            notifyChanged();
            if (!recordingNow) {
                launchSystemInstaller(target);
            }
        } catch (Exception e) {
            synchronized (this) {
                status = "error";
                waitingRecordingStop = false;
                pendingPermissionInstall = false;
                error = e.getMessage() == null ? "下载更新失败" : e.getMessage();
            }
            notifyChanged();
        }
    }

    public void onResumeCheckPermission() {
        File apk;
        synchronized (this) {
            boolean canInstall = Build.VERSION.SDK_INT < Build.VERSION_CODES.O
                    || context.getPackageManager().canRequestPackageInstalls();
            boolean hasApk = preparedApk != null && preparedApk.isFile();
            if (!shouldResumeAfterPermission(pendingPermissionInstall, canInstall, hasApk)) {
                return;
            }
            pendingPermissionInstall = false;
            status = "ready_to_install";
            apk = preparedApk;
        }
        notifyChanged();
        launchSystemInstaller(apk);
    }

    public void onRecordingStopped() {
        File apk;
        synchronized (this) {
            if (!waitingRecordingStop || preparedApk == null || !preparedApk.isFile()) {
                return;
            }
            waitingRecordingStop = false;
            status = "ready_to_install";
            apk = preparedApk;
        }
        notifyChanged();
        launchSystemInstaller(apk);
    }

    private void launchSystemInstaller(File apkFile) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                && !context.getPackageManager().canRequestPackageInstalls()) {
            synchronized (this) {
                pendingPermissionInstall = true;
                status = "awaiting_install_permission";
            }
            notifyChanged();
            Intent permIntent = new Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + context.getPackageName())
            );
            permIntent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            context.startActivity(permIntent);
            return;
        }
        Uri contentUri = FileProvider.getUriForFile(
                context,
                context.getPackageName() + ".fileprovider",
                apkFile
        );
        Intent install = new Intent(Intent.ACTION_VIEW);
        install.setDataAndType(contentUri, "application/vnd.android.package-archive");
        install.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(install);
    }

    private String runRustManifestVerifier(File manifestFile, String pubKeyHex) throws Exception {
        File binary = new File(context.getApplicationInfo().nativeLibraryDir, "libmemobaton_rust_server.so");
        if (!binary.isFile()) {
            throw new IOException("缺少内置验签组件");
        }
        Process proc = new ProcessBuilder(
                binary.getAbsolutePath(),
                "verify-update-manifest",
                "--file", manifestFile.getAbsolutePath(),
                "--public-key", pubKeyHex,
                "--json"
        ).start();
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        try (InputStream in = proc.getInputStream()) {
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) > 0) {
                if (out.size() + n > MAX_MANIFEST_BYTES) {
                    proc.destroy();
                    throw new IOException("清单输出超出限制");
                }
                out.write(buf, 0, n);
            }
        }
        int code = proc.waitFor();
        if (code != 0) {
            throw new IOException("更新清单签名验证失败");
        }
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    private static byte[] downloadBytes(String rawUrl, int maxBytes) throws Exception {
        HttpURLConnection conn = openCheckedConnection(rawUrl);
        try {
            int code = conn.getResponseCode();
            if (code < 200 || code >= 300) {
                throw new IOException("下载返回 HTTP " + code);
            }
            try (InputStream in = conn.getInputStream();
                 ByteArrayOutputStream out = new ByteArrayOutputStream()) {
                byte[] buf = new byte[8192];
                int n;
                while ((n = in.read(buf)) > 0) {
                    if (out.size() + n > maxBytes) throw new IOException("响应超出大小限制");
                    out.write(buf, 0, n);
                }
                return out.toByteArray();
            }
        } finally {
            conn.disconnect();
        }
    }

    private static void downloadFile(String rawUrl, File dest, int maxBytes) throws Exception {
        HttpURLConnection conn = openCheckedConnection(rawUrl);
        try {
            int code = conn.getResponseCode();
            if (code < 200 || code >= 300) {
                throw new IOException("下载返回 HTTP " + code);
            }
            int total = 0;
            try (InputStream in = conn.getInputStream();
                 FileOutputStream out = new FileOutputStream(dest)) {
                byte[] buf = new byte[16 * 1024];
                int n;
                while ((n = in.read(buf)) > 0) {
                    total += n;
                    if (total > maxBytes) throw new IOException("APK 超出大小限制");
                    out.write(buf, 0, n);
                }
            }
        } finally {
            conn.disconnect();
        }
    }

    private static HttpURLConnection openCheckedConnection(String rawUrl) throws Exception {
        String current = rawUrl;
        for (int hops = 0; hops < 4; hops++) {
            URL url = new URL(current);
            if (!"https".equalsIgnoreCase(url.getProtocol())) {
                throw new IOException("更新下载仅允许 HTTPS");
            }
            HttpURLConnection conn = (HttpURLConnection) url.openConnection();
            conn.setInstanceFollowRedirects(false);
            conn.setConnectTimeout(15_000);
            conn.setReadTimeout(60_000);
            conn.setRequestProperty("Cache-Control", "no-cache");
            int code = conn.getResponseCode();
            if (code == 301 || code == 302 || code == 303 || code == 307 || code == 308) {
                String loc = conn.getHeaderField("Location");
                conn.disconnect();
                if (loc == null || loc.isEmpty()) throw new IOException("重定向缺少地址");
                URL next = new URL(url, loc);
                String host = next.getHost() == null ? "" : next.getHost().toLowerCase(Locale.ROOT);
                boolean allowed = "release-assets.githubusercontent.com".equals(host)
                        || ("github.com".equals(host) && next.getPath().startsWith("/gyf2026/MemoBaton/releases/download/"));
                if (!allowed) throw new IOException("拒绝重定向至不受信任地址");
                current = next.toString();
                continue;
            }
            return conn;
        }
        throw new IOException("重定向次数过多");
    }
}
