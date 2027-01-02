package org.memobaton.android;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

public final class MobileBridgePolicyTest {
    @Test
    public void normalizesSafeMobileAssetPathsAndBlocksTraversal() {
        assertEquals("index.html", MainActivity.normalizeMobileAssetPath("/"));
        assertEquals("index.html", MainActivity.normalizeMobileAssetPath(""));
        assertEquals("assets/index-abc.js", MainActivity.normalizeMobileAssetPath("/assets/index-abc.js"));
        assertEquals("settings/targets", MainActivity.normalizeMobileAssetPath("/settings/targets"));

        assertNull(MainActivity.normalizeMobileAssetPath("/../secret"));
        assertNull(MainActivity.normalizeMobileAssetPath("/assets/../../etc/passwd"));
        assertNull(MainActivity.normalizeMobileAssetPath("/%2e%2e/secret"));
        assertNull(MainActivity.normalizeMobileAssetPath("/assets%5cfoo.js"));
        assertNull(MainActivity.normalizeMobileAssetPath("/foo\\bar"));
        assertNull(MainActivity.normalizeMobileAssetPath("/foo\0bar"));
    }

    @Test
    public void mapsExpectedMimeTypesAndExtensions() {
        assertEquals("text/html", MainActivity.mimeTypeForPath("index.html"));
        assertEquals("application/javascript", MainActivity.mimeTypeForPath("assets/app.js"));
        assertEquals("text/css", MainActivity.mimeTypeForPath("assets/app.css"));
        assertEquals("image/svg+xml", MainActivity.mimeTypeForPath("icon.svg"));
        assertEquals("application/json", MainActivity.mimeTypeForPath("manifest.json"));
        assertEquals("image/png", MainActivity.mimeTypeForPath("logo.png"));
        assertTrue(MainActivity.hasFileExtension("assets/app.js"));
        assertFalse(MainActivity.hasFileExtension("memories/search"));
    }

    @Test
    public void enforcesStrictSameOriginAndHeaderAllowlist() {
        assertTrue(MainActivity.isSameOrigin("http://127.0.0.1:8766", "http://127.0.0.1:8766/api/status"));
        assertTrue(MainActivity.isSameOrigin("https://memobaton.example.com", "https://memobaton.example.com:443/api/memories"));
        assertFalse(MainActivity.isSameOrigin("http://127.0.0.1:8766", "http://127.0.0.1:8765/api/status"));
        assertFalse(MainActivity.isSameOrigin("http://127.0.0.1:8766", "https://127.0.0.1:8766/api/status"));
        assertFalse(MainActivity.isSameOrigin("https://memobaton.example.com", "https://evil.example.com/api/status"));

        assertTrue(MainActivity.isAllowedProxyHeader("Authorization"));
        assertTrue(MainActivity.isAllowedProxyHeader("x-memobaton-admin"));
        assertTrue(MainActivity.isAllowedProxyHeader("x-memobaton-instance-id"));
        assertTrue(MainActivity.isAllowedProxyHeader("x-memobaton-pair-secret"));
        assertTrue(MainActivity.isAllowedProxyHeader("x-memophin-admin"));
        assertTrue(MainActivity.isAllowedProxyHeader("x-memophin-instance-id"));
        assertTrue(MainActivity.isAllowedProxyHeader("x-memophin-pair-secret"));
        assertTrue(MainActivity.isAllowedProxyHeader("Range"));
        assertTrue(MainActivity.isAllowedProxyHeader("Content-Type"));
        assertTrue(MainActivity.isAllowedProxyHeader("recording-id"));
        assertFalse(MainActivity.isAllowedProxyHeader("Cookie"));
        assertFalse(MainActivity.isAllowedProxyHeader("Host"));
        assertFalse(MainActivity.isAllowedProxyHeader("Origin"));
    }

    @Test
    public void enforcesCrossOriginPairingAndProbeAllowlistAndBinaryContentType() {
        assertTrue(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/pair/preview"));
        assertTrue(MainActivity.isAllowedCrossOriginPairingOrProbe("POST", "https://home.example.com/api/pair/claim"));
        assertTrue(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/instance"));
        assertTrue(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/status"));
        assertTrue(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "http://127.0.0.1:8766/api/status"));
        assertTrue(MainActivity.isAllowedCrossOriginPairingOrProbe("POST", "http://localhost:8766/api/pair/claim"));

        // Wrong method, non-allowlisted paths, query strings, public HTTP, and userinfo must be rejected.
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("POST", "https://home.example.com/api/pair/preview"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/pair/claim"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/memories"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("POST", "https://home.example.com/api/admin/plugins/x/enable"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/status?x=1"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://home.example.com/api/status/extra"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "http://192.169.1.5:8766/api/status"));
        assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", "https://user:pass@home.example.com/api/status"));

        assertTrue(MainActivity.isBinaryContentType("audio/wav"));
        assertTrue(MainActivity.isBinaryContentType("audio/mpeg; charset=binary"));
        assertTrue(MainActivity.isBinaryContentType("application/octet-stream"));
        assertFalse(MainActivity.isBinaryContentType("application/json"));
        assertFalse(MainActivity.isBinaryContentType("text/plain; charset=utf-8"));
    }

    @Test
    public void lanHttpAcceptsOnlyPrivateLiteralsAndOnlyPairingRoutes() {
        for (String host : new String[]{"10.0.0.1","172.16.0.1","172.31.255.254","192.168.1.5","[fc00::1]","[fd12:ab::2]"}) {
            String base = "http://" + host + ":8766";
            assertTrue(host, MainActivity.isAllowedCrossOriginPairingOrProbe("POST", base + "/api/pair/claim"));
            assertFalse(MainActivity.isAllowedCrossOriginPairingOrProbe("GET", base + "/api/todos"));
        }
        for (String host : new String[]{"172.15.0.1","172.32.0.1","100.64.1.1","169.254.1.1","10.0.0.1.example",
                "10.0.0.1@external.example","10.012.1.1","10.0.0.300","[fe80::1]","[2001:db8::1]","[::ffff:192.168.0.1]"}) {
            assertFalse(host, MainActivity.isAllowedPairingOrProbeTargetUrl("http://" + host + ":8766"));
        }
    }

    @Test
    public void validatesModelDownloadUrlsAndSha256() throws Exception {
        assertEquals("https://models.example.com/a.onnx",
                MemoBatonHostService.validateModelDownloadUrl("https://models.example.com/a.onnx"));
        assertEquals("http://127.0.0.1:9000/a.onnx",
                MemoBatonHostService.validateModelDownloadUrl("http://127.0.0.1:9000/a.onnx"));
        assertTrue(MemoBatonHostService.isValidSha256Hex("a".repeat(64)));
        assertFalse(MemoBatonHostService.isValidSha256Hex("short"));
        assertFalse(MemoBatonHostService.isValidSha256Hex("z".repeat(64)));
        try {
            MemoBatonHostService.validateModelDownloadUrl("http://evil.example.com/a.onnx");
            throw new AssertionError("expected IOException for non-https non-loopback model URL");
        } catch (java.io.IOException expected) {
            // ok
        }
    }

    @Test
    public void rustTokensKeepDistinctKeys() {
        assertNotEquals(
                "local_console_token",
                MemoBatonHostService.PREF_RUST_LOCAL_CONSOLE_TOKEN
        );
        assertNotEquals(
                "local_recording_token",
                MemoBatonHostService.PREF_RUST_LOCAL_RECORDING_TOKEN
        );
        assertFalse(MemoBatonHostService.PREF_RUST_INSTANCE_ID.isEmpty());
        assertNotEquals(0, R.string.auth_gate);
    }

    @Test
    public void onlyResolvesRustTargetsForLocalTokens() {
        assertTrue(MainActivity.isLocalRustTarget("local-rust", null));
        assertTrue(MainActivity.isLocalRustTarget("local", null));
        assertFalse(MainActivity.isLocalRustTarget("local-python", null));
        assertFalse(MainActivity.isLocalRustTarget("office", null));
        TargetPrefsStore.TargetDescriptor customLocal = new TargetPrefsStore.TargetDescriptor(
                "custom", "local", "rust", "http://127.0.0.1:8766", "");
        assertTrue(MainActivity.isLocalRustTarget("custom", customLocal));
        TargetPrefsStore.TargetDescriptor remote = new TargetPrefsStore.TargetDescriptor(
                "local", "remote", "remote", "https://office.example", "");
        assertFalse(MainActivity.isLocalRustTarget("local", remote));
    }

    @Test public void oversizedResponsesCannotReturnTruncatedSuccessfulAudio() throws Exception {
        byte[] audio = new byte[8193];
        assertEquals(8193, MainActivity.readLimited(new java.io.ByteArrayInputStream(audio), 8193).length);
        org.junit.Assert.assertThrows(java.io.IOException.class,
                () -> MainActivity.readLimited(new java.io.ByteArrayInputStream(audio), 8192));
    }

    @Test public void preservesPairingPrefixWithoutExpandingProxyAccess() {
        String base = "https://example.test/team";
        assertTrue(MainActivity.isBoundPairingOrProbe("GET", base + "/api/pair/preview", base));
        assertTrue(MainActivity.isBoundPairingOrProbe("POST", base + "/api/pair/claim", base));
        assertFalse(MainActivity.isBoundPairingOrProbe("POST", base + "/api/pair/claim?x=1", base));
        assertFalse(MainActivity.isBoundPairingOrProbe("GET", base + "/api/admin", base));
        assertFalse(MainActivity.isBoundPairingOrProbe("GET", base + "2/api/pair/preview", base));
        assertFalse(MainActivity.isBoundPairingOrProbe("GET", base + "/../api/instance", base + "/.."));
        assertFalse(MainActivity.isBoundPairingOrProbe("GET", "https://other.test/api/instance", base));
    }

    @Test public void scannerAndDeepLinkShareTheSameBoundPairingFragment() {
        String url = "https://office.example/team/mobile/#pair=abcdefgh1234";
        String deepLink = "memobaton" + SCHEME_SUFFIX + "://pair?url=https%3A%2F%2Foffice.example%2Fteam%2Fmobile%2F%23pair%3Dabcdefgh1234";
        String result = MainActivity.pairingHash(MainActivity.parseHttpPairingUrl(url));
        assertEquals("#pair_url=" + deepLink.split("url=")[1], result);
        assertEquals(result, MainActivity.pairingHash(MainActivity.extractPairingFromIntentUri(deepLink)));
        assertEquals("", MainActivity.pairingHash(MainActivity.extractPairingFromIntentUri("memobaton" + SCHEME_SUFFIX + "://pair#pair=abcdefgh1234")));
        for (String bad : new String[]{null, "javascript:alert(1)", "https://evil.example/#pair=short",
                "http://office.example/#pair=abcdefgh1234", "https://office.example/?foo=1#pair=abcdefgh1234"}) {
            assertEquals("", MainActivity.pairingHash(MainActivity.parseHttpPairingUrl(bad)));
        }
    }

    @Test public void restrictsLocalCoreToExplicitLocalMode() {
        assertTrue(MemoBatonHostService.canStartCore("local", MemoBatonHostService.ACTION_START));
        assertFalse(MemoBatonHostService.canStartCore(null, MemoBatonHostService.ACTION_START));
        assertFalse(MemoBatonHostService.canStartCore("remote", MemoBatonHostService.ACTION_START));
        assertFalse(MemoBatonHostService.canStartCore("local", MemoBatonHostService.ACTION_RECORD_START));
    }

    private static final String SCHEME_SUFFIX = "isolated".equals(BuildConfig.BUILD_TYPE) ? "-isolated" : "";

    @Test public void scanAndExplicitIntentRejectOtherVariant() {
        boolean isolated = !SCHEME_SUFFIX.isEmpty();
        for (String product : new String[]{"memobaton", "memophin"}) {
            String tail = "://pair?url=https%3A%2F%2Foffice.example%2F%23pair%3Dabcdefgh1234";
            String own = product + SCHEME_SUFFIX + tail;
            String other = product + (isolated ? "" : "-isolated") + tail;
            assertFalse(MainActivity.scanPairingHash(own).isEmpty());
            assertTrue(MainActivity.extractPairingFromIntentUri(own) != null);
            assertEquals("", MainActivity.scanPairingHash(other));
            assertNull(MainActivity.extractPairingFromIntentUri(other));
        }
        assertEquals(isolated, TailscaleBridge.Hostname.fromModel("Pixel 8").endsWith("-isolated"));
        assertEquals(524288, MainActivity.proxyResponseLimit("/api/recordings/82/audio"));
    }

    @Test public void separateTestHostAndDeepLink() {
        boolean isolated = "isolated".equals(BuildConfig.BUILD_TYPE);
        assertEquals(isolated ? "org.memobaton.android.isolated" : "org.memobaton.android",
                BuildConfig.APPLICATION_ID);
        assertEquals(isolated ? 18766 : 8766, MemoBatonHostService.CORE_PORT);
        assertEquals(isolated, MainActivity.extractPairingFromIntentUri(
                "memobaton-isolated://pair#pair=abcdefgh1234") != null);
    }

    @Test public void restrictsSamplePromptToExactLocalGet() {
        String url = MemoBatonHostService.LOOPBACK_URL + "/api/recordings/voice-sample";
        assertTrue(MainActivity.isLocalSampleText("local", "rust", "GET", url));
        assertFalse(MainActivity.isLocalSampleText("local", "rust", "POST", url));
        assertFalse(MainActivity.isLocalSampleText("remote", "rust", "GET", url));
        assertFalse(MainActivity.isLocalSampleText("local", "rust", "GET", url + "?client=phone"));
        assertFalse(MainActivity.isLocalSampleText("local", "rust", "GET", url.replace(String.valueOf(MemoBatonHostService.CORE_PORT), "8767")));
    }

    @Test
    public void recorderCredentialIsLimitedToTheExactLocalRustStatusProbe() {
        String status = MemoBatonHostService.LOOPBACK_URL + "/api/recordings/status";
        assertTrue(MainActivity.isLocalRecordingStatus("local", "rust", "GET", status));
        assertFalse(MainActivity.isLocalRecordingStatus("remote", "rust", "GET", status));
        assertFalse(MainActivity.isLocalRecordingStatus("local", "python", "GET", status));
        assertFalse(MainActivity.isLocalRecordingStatus("local", "rust", "POST", status));
        for (String url : new String[]{status + "?client=phone", status + "/extra",
                status.replace(String.valueOf(MemoBatonHostService.CORE_PORT), "9999"), status.replace("127.0.0.1", "example.invalid"),
                status.replace("/recordings/status", "/recordings"), status.replace("/recordings", "")}) {
            assertFalse(MainActivity.isLocalRecordingStatus("local", "rust", "GET", url));
        }
    }

    @Test
    public void parsesPairingDeepLinksSafelyAndRedactsSecretsInLogs() {
        MainActivity.PairingIntentData mbFrag =
                MainActivity.extractPairingFromIntentUri("memobaton" + SCHEME_SUFFIX + "://pair#pair=abcdefgh1234");
        assertEquals("", mbFrag.baseUrl);
        assertEquals("abcdefgh1234", mbFrag.secret);

        MainActivity.PairingIntentData mbWrapped = MainActivity.extractPairingFromIntentUri(
                "memobaton" + SCHEME_SUFFIX + "://pair?url=https%3A%2F%2Foffice.example%3A8766%2F%23pair%3DsecretToken99");
        assertEquals("https://office.example:8766", mbWrapped.baseUrl);
        assertEquals("secretToken99", mbWrapped.secret);
        assertTrue(MainActivity.isAllowedPairingOrProbeTargetUrl(mbWrapped.baseUrl));

        MainActivity.PairingIntentData frag =
                MainActivity.extractPairingFromIntentUri("memophin" + SCHEME_SUFFIX + "://pair#pair=abcdefgh1234");
        assertEquals("", frag.baseUrl);
        assertEquals("abcdefgh1234", frag.secret);

        MainActivity.PairingIntentData wrapped = MainActivity.extractPairingFromIntentUri(
                "memophin" + SCHEME_SUFFIX + "://pair?url=https%3A%2F%2Foffice.example%3A8766%2F%23pair%3DsecretToken99");
        assertEquals("https://office.example:8766", wrapped.baseUrl);
        assertEquals("secretToken99", wrapped.secret);

        MainActivity.PairingIntentData direct = MainActivity.extractPairingFromIntentUri(
                "memophin" + SCHEME_SUFFIX + "://pair?base=http%3A%2F%2F192.168.1.5%3A8766&pair=pairSecret42");
        assertEquals("http://192.168.1.5:8766", direct.baseUrl);
        assertEquals("pairSecret42", direct.secret);
        assertTrue(MainActivity.isAllowedPairingOrProbeTargetUrl(direct.baseUrl));

        assertNull(MainActivity.extractPairingFromIntentUri("https://office.example/#pair=abcdefgh1234"));
        assertNull(MainActivity.extractPairingFromIntentUri("memobaton://other#pair=abcdefgh1234"));
        assertNull(MainActivity.extractPairingFromIntentUri("memophin://other#pair=abcdefgh1234"));
        assertNull(MainActivity.extractPairingFromIntentUri("memobaton://pair#pair=short"));
        assertNull(MainActivity.extractPairingFromIntentUri("memophin://pair?url=ftp%3A%2F%2Fhost%2F%23pair%3Dabcdefgh1234"));
        assertNull(MainActivity.extractPairingFromIntentUri("memobaton://pair?url=https%3A%2F%2Fuser%3Apass%40host%2F%23pair%3Dabcdefgh1234"));

        assertEquals(
                "https://memobaton-mobile.local/#pair=[REDACTED]",
                MainActivity.redactUrlForLog("https://memobaton-mobile.local/#pair=secretValue123")
        );
        assertEquals(
                "https://memobaton-mobile.local/#pair_url=[REDACTED]",
                MainActivity.redactUrlForLog("https://memobaton-mobile.local/#pair_url=https%3A%2F%2Fhost%2F%23pair%3DsecretValue123")
        );
        assertEquals(
                "memobaton://pair?pair=[REDACTED]&token=[REDACTED]",
                MainActivity.redactUrlForLog("memobaton://pair?pair=secretValue123&token=lk_abc123")
        );
        assertEquals(
                "error lk_[REDACTED]",
                MainActivity.redactUrlForLog("error lk_supersecret_token")
        );
        assertEquals(
                "https://memobaton-mobile.local/",
                MainActivity.stripFragment("https://memobaton-mobile.local/#pair=secretValue123")
        );
    }

    @Test
    public void centerInviteScanParsingAndRedaction() {
        String secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        String pub = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        String lan = "http://192.168.1.20:8766/#center-invite=inv-1." + secret + "." + pub;
        String hash = MainActivity.scanPairingHash(lan);
        assertTrue(hash.startsWith("#center_invite_url="));

        String https = "https://hub.example.com/#center-invite=inv-2." + secret + "." + pub.toUpperCase(java.util.Locale.ROOT);
        assertTrue(MainActivity.scanPairingHash(https).startsWith("#center_invite_url="));

        assertEquals("", MainActivity.scanPairingHash("http://evil.example.com/#center-invite=inv-1." + secret + "." + pub));
        assertEquals("", MainActivity.scanPairingHash("https://hub.example.com/#center-invite=inv-1.short." + pub));
        assertEquals("", MainActivity.scanPairingHash("https://hub.example.com/#center-invite=inv-1." + secret + ".deadbeef"));

        assertEquals(
                "https://memobaton-mobile.local/#center_invite_url=[REDACTED]",
                MainActivity.redactUrlForLog("https://memobaton-mobile.local/" + hash)
        );
        assertEquals(
                "https://hub.example.com/#center-invite=[REDACTED]",
                MainActivity.redactUrlForLog(https)
        );
    }

    @Test
    public void allowsExternalHubUrlsOnlyForSystemBrowserAndRejectsUnsafeSchemes() {
        assertTrue(MainActivity.isAllowedExternalHubUrl("https://hub-b.example/#agent-setup=cloud"));
        assertTrue(MainActivity.isAllowedExternalHubUrl("https://hub-b.ts.net/#agent-setup=remote"));
        assertTrue(MainActivity.isAllowedExternalHubUrl("http://192.168.1.20:8766/#agent-setup=remote"));

        assertFalse(MainActivity.isAllowedExternalHubUrl("http://evil.example/#agent-setup=cloud"));
        assertFalse(MainActivity.isAllowedExternalHubUrl("http://127.0.0.1:8766/#agent-setup=remote"));
        assertFalse(MainActivity.isAllowedExternalHubUrl("javascript:alert(1)"));
        assertFalse(MainActivity.isAllowedExternalHubUrl("file:///etc/passwd"));
        assertFalse(MainActivity.isAllowedExternalHubUrl("https://user:pass@hub-b.example/"));
    }
}
