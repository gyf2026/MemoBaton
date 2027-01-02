package org.memobaton.android;

import org.junit.Test;
import static org.junit.Assert.*;

public class AppUpdaterTest {
    private static final String SHA_A =
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    @Test
    public void rejectsUnsignedOrTraversalApkNames() {
        assertTrue(AppUpdater.isSignedApkFilename("memobaton-android-1.0.1-rustOnly-arm64-v8a-signed.apk"));
        assertFalse(AppUpdater.isSignedApkFilename("memobaton-android-1.0.1-rustOnly-arm64-v8a-unsigned.apk"));
        assertFalse(AppUpdater.isSignedApkFilename("../evil-signed.apk"));
        assertFalse(AppUpdater.isSignedApkFilename("sub/evil-signed.apk"));
    }

    @Test
    public void selectsNewerSignedAndroidReleaseOnly() {
        String manifest = "{"
                + "\"tag\":\"v1.0.1\","
                + "\"targets\":{"
                + "\"android-arm64\":{"
                + "\"version\":\"1.0.1\","
                + "\"version_code\":10001,"
                + "\"file\":\"memobaton-android-1.0.1-rustOnly-arm64-v8a-signed.apk\","
                + "\"sha256\":\"" + SHA_A + "\","
                + "\"size_bytes\":123456"
                + "}}}";
        AppUpdater.AndroidCandidate picked = AppUpdater.selectAndroidUpdate(manifest, 10000);
        assertNotNull(picked);
        assertEquals("1.0.1", picked.version);
        assertEquals(10001, picked.versionCode);

        // Same or older version code must not trigger downgrade/reinstall.
        assertNull(AppUpdater.selectAndroidUpdate(manifest, 10001));
        assertNull(AppUpdater.selectAndroidUpdate(manifest, 10002));
    }

    @Test
    public void rejectsUnsignedAndroidTargetInManifest() {
        String manifest = "{"
                + "\"tag\":\"v1.0.1\","
                + "\"targets\":{"
                + "\"android-arm64\":{"
                + "\"version\":\"1.0.1\","
                + "\"version_code\":10001,"
                + "\"file\":\"memobaton-android-1.0.1-rustOnly-arm64-v8a-unsigned.apk\","
                + "\"sha256\":\"" + SHA_A + "\","
                + "\"size_bytes\":123456"
                + "}}}";
        assertNull(AppUpdater.selectAndroidUpdate(manifest, 10000));
    }

    @Test
    public void defersInstallWhileRecordingActive() {
        assertEquals("waiting_recording_stop", AppUpdater.nextInstallStatus(true));
        assertEquals("ready_to_install", AppUpdater.nextInstallStatus(false));
    }

    @Test
    public void resumesInstallAfterUnknownSourcesPermissionGranted() {
        assertTrue(AppUpdater.shouldResumeAfterPermission(true, true, true));
        assertFalse(AppUpdater.shouldResumeAfterPermission(false, true, true));
        assertFalse(AppUpdater.shouldResumeAfterPermission(true, false, true));
        assertFalse(AppUpdater.shouldResumeAfterPermission(true, true, false));
    }
}
