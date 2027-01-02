package org.memobaton.android;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

import java.io.BufferedReader;
import java.io.File;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

public class LocalHostControlServerTest {
    @Rule
    public TemporaryFolder tmp = new TemporaryFolder();

    private static String readBody(HttpURLConnection conn) throws Exception {
        InputStream stream = conn.getResponseCode() >= 400 ? conn.getErrorStream() : conn.getInputStream();
        if (stream == null) return "";
        try (BufferedReader r = new BufferedReader(new InputStreamReader(stream, StandardCharsets.UTF_8))) {
            StringBuilder sb = new StringBuilder();
            String line;
            while ((line = r.readLine()) != null) sb.append(line);
            return sb.toString();
        }
    }

    @Test
    public void enforcesBearerAuthAndMatchesServerContract() throws Exception {
        File tokenFile = new File(tmp.getRoot(), ".android-control-token");
        AtomicBoolean micAllowed = new AtomicBoolean(true);
        AtomicBoolean capturing = new AtomicBoolean(true);
        List<String> dispatched = new ArrayList<>();

        try (LocalHostControlServer server = new LocalHostControlServer(tokenFile, new LocalHostControlServer.Delegate() {
            @Override
            public LocalHostControlServer.StatusSnapshot readStatus() {
                return new LocalHostControlServer.StatusSnapshot(capturing.get(), capturing.get() ? "recording" : "idle", 4);
            }

            @Override
            public LocalHostControlServer.ControlResult handleRecordAction(String action) {
                if ("start".equals(action) && !micAllowed.get()) {
                    return LocalHostControlServer.ControlResult.error(412, "mic_permission_missing", "mic required");
                }
                dispatched.add(action);
                if ("start".equals(action)) capturing.set(true);
                if ("pause".equals(action) || "stop".equals(action)) capturing.set(false);
                return LocalHostControlServer.ControlResult.ok(action);
            }
        })) {
            assertTrue(server.baseUrl().startsWith("http://127.0.0.1:"));
            assertTrue(tokenFile.isFile());
            String token = new String(Files.readAllBytes(tokenFile.toPath()), StandardCharsets.UTF_8).trim();
            assertEquals(64, token.length());

            // Missing auth rejected.
            HttpURLConnection noAuth = (HttpURLConnection) new URL(server.baseUrl() + "/control/status").openConnection();
            assertEquals(401, noAuth.getResponseCode());
            noAuth.disconnect();

            // Wrong auth rejected.
            HttpURLConnection badAuth = (HttpURLConnection) new URL(server.baseUrl() + "/control/status").openConnection();
            badAuth.setRequestProperty("Authorization", "Bearer wrong");
            assertEquals(401, badAuth.getResponseCode());
            badAuth.disconnect();

            // Authorized status matches memobaton-server JSON pointers.
            HttpURLConnection okStatus = (HttpURLConnection) new URL(server.baseUrl() + "/control/status").openConnection();
            okStatus.setRequestProperty("Authorization", "Bearer " + token);
            assertEquals(200, okStatus.getResponseCode());
            String statusBody = readBody(okStatus);
            okStatus.disconnect();
            assertEquals("{\"ok\":true,\"snapshot\":{\"recording\":{\"active\":true,\"state\":\"recording\"},\"queue\":{\"pending\":4}}}", statusBody);

            // Valid control actions dispatch cleanly.
            for (String action : new String[]{"pause", "start", "stop"}) {
                HttpURLConnection post = (HttpURLConnection) new URL(server.baseUrl() + "/control/record").openConnection();
                post.setRequestMethod("POST");
                post.setDoOutput(true);
                post.setRequestProperty("Authorization", "Bearer " + token);
                post.setRequestProperty("Content-Type", "application/json");
                try (OutputStream out = post.getOutputStream()) {
                    out.write(("{\"action\":\"" + action + "\"}").getBytes(StandardCharsets.UTF_8));
                }
                assertEquals(200, post.getResponseCode());
                post.disconnect();
            }
            assertEquals(List.of("pause", "start", "stop"), dispatched);

            // Invalid action rejected.
            HttpURLConnection badAction = (HttpURLConnection) new URL(server.baseUrl() + "/control/record").openConnection();
            badAction.setRequestMethod("POST");
            badAction.setDoOutput(true);
            badAction.setRequestProperty("Authorization", "Bearer " + token);
            badAction.setRequestProperty("Content-Type", "application/json");
            try (OutputStream out = badAction.getOutputStream()) {
                out.write("{\"action\":\"erase\"}".getBytes(StandardCharsets.UTF_8));
            }
            assertEquals(400, badAction.getResponseCode());
            badAction.disconnect();

            // Mic permission denied returns 412 without dispatching.
            micAllowed.set(false);
            HttpURLConnection denied = (HttpURLConnection) new URL(server.baseUrl() + "/control/record").openConnection();
            denied.setRequestMethod("POST");
            denied.setDoOutput(true);
            denied.setRequestProperty("Authorization", "Bearer " + token);
            denied.setRequestProperty("Content-Type", "application/json");
            try (OutputStream out = denied.getOutputStream()) {
                out.write("{\"action\":\"start\"}".getBytes(StandardCharsets.UTF_8));
            }
            assertEquals(412, denied.getResponseCode());
            denied.disconnect();
        }
        assertFalse(tokenFile.exists());
    }
}
