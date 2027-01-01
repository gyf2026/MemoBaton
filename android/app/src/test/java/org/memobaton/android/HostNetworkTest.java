package org.memobaton.android;

import org.junit.Test;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.FutureTask;

import static org.junit.Assert.*;

public final class HostNetworkTest {
    @Test public void rejectsStaleInstanceAndRemoteModeEvenWhenClosing() {
        for (String action : new String[]{"lan_on", "serve", "funnel", "login", "off", "lan_off", "refresh"}) {
            assertNotEquals(0, HostNetwork.validate(action, "previous", "current", true));
            assertNotEquals(0, HostNetwork.validate(action, "", "", true));
            assertEquals(0, HostNetwork.validate(action, "current", "current", true));
        }
    }

    @Test public void unreadyHostCanOnlyReduceExposure() {
        for (String action : new String[]{null, "", "auto", "lan_on", "serve", "funnel", "login"}) {
            assertNotEquals(0, HostNetwork.validate(action, "id", "id", false));
        }
        for (String action : new String[]{"off", "lan_off"}) {
            assertEquals(0, HostNetwork.validate(action, "id", "id", false));
        }
        assertNotEquals(0, HostNetwork.validate(null, "id", "id", true));
        assertNotEquals(0, HostNetwork.validate("auto", "id", "id", true));
    }

    @Test public void loginAndServiceUrlsAreNotInterchangeable() {
        String login = "https://login.tailscale.com/a/temporary";
        String service = "https://phone.test.ts.net";
        assertEquals(login, HostNetwork.safeHttps(login, true));
        assertEquals(service, HostNetwork.safeHttps(service + "/", false));
        assertEquals("", HostNetwork.safeHttps(login, false));
        assertEquals("", HostNetwork.safeHttps(service, true));
        for (String bad : new String[]{null, "http://login.tailscale.com/a", "intent://login.tailscale.com/a",
                "https://login.tailscale.com.example/", "https://user@login.tailscale.com/",
                "https://host.ts.net:1234/", "https://host.ts.net/a", "https://host.ts.net/?auth=secret",
                "https://fake.ts.net.example", "https://host.ts.net@bad.invalid/"}) {
            assertEquals("", HostNetwork.safeHttps(bad, false));
            assertEquals("", HostNetwork.safeHttps(bad, true));
        }
    }

    @Test public void probeRequiresMatchingIdentityAndNoRedirect() throws Exception {
        assertTrue(probe("200 OK", "{\"instance_id\":\"demo\"}"));
        assertFalse(probe("403 Forbidden", "{\"instance_id\":\"demo\"}"));
        assertFalse(probe("302 Found", "{\"instance_id\":\"demo\"}"));
        assertFalse(probe("200 OK", "{\"instance_id\":\"other\"}"));
        assertFalse(probe("200 OK", "missing JSON"));
    }

    @Test public void publicAcceptsRejectsInvalidAndUnreachableUrls() {
        assertFalse(HostNetwork.publicAccepts("", "demo"));
        assertFalse(HostNetwork.publicAccepts(null, "demo"));
        assertFalse(HostNetwork.publicAccepts("https://example.invalid", ""));
        assertFalse(HostNetwork.publicAccepts("not-a-url", "demo"));
    }

    @Test public void publicAcceptsVerifiesInstanceIdOverHttp() throws Exception {
        assertTrue(publicProbe("200 OK", "{\"instance_id\":\"demo\"}"));
        assertFalse(publicProbe("200 OK", "{\"instance_id\":\"other\"}"));
        assertFalse(publicProbe("403 Forbidden", "{\"instance_id\":\"demo\"}"));
        assertFalse(publicProbe("302 Found", "{\"instance_id\":\"demo\"}"));
    }

    @Test public void autoRestoreRequiresMatchingInstanceReadyAndSavedExposure() {
        assertTrue(HostNetwork.shouldAutoRestore("inst-1", "inst-1", true, "funnel", false));
        assertTrue(HostNetwork.shouldAutoRestore("inst-1", "inst-1", true, "serve", false));
        assertTrue(HostNetwork.shouldAutoRestore("inst-1", "inst-1", true, "off", true));
        assertTrue(HostNetwork.shouldAutoRestore("inst-1", "inst-1", true, "funnel", true));
        assertFalse(HostNetwork.shouldAutoRestore("inst-1", "inst-2", true, "funnel", true));
        assertFalse(HostNetwork.shouldAutoRestore("", "inst-1", true, "funnel", true));
        assertFalse(HostNetwork.shouldAutoRestore("inst-1", "", true, "funnel", true));
        assertFalse(HostNetwork.shouldAutoRestore("inst-1", "inst-1", false, "funnel", true));
        assertFalse(HostNetwork.shouldAutoRestore("inst-1", "inst-1", true, "off", false));
    }

    private static boolean publicProbe(String status, String body) throws Exception {
        try (ServerSocket listener = new ServerSocket()) {
            listener.bind(new InetSocketAddress("127.0.0.1", 0));
            listener.setSoTimeout(2000);
            FutureTask<Void> server = new FutureTask<>(() -> {
                try (Socket s = listener.accept()) {
                    s.setSoTimeout(2000);
                    BufferedReader r = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.US_ASCII));
                    String line = r.readLine();
                    assertTrue(line != null && line.startsWith("GET /api/instance "));
                    while ((line = r.readLine()) != null && !line.isEmpty()) {}
                    byte[] payload = body.getBytes(StandardCharsets.UTF_8);
                    String reply = "HTTP/1.1 " + status + "\r\nContent-Length: " + payload.length + "\r\nConnection: close\r\n\r\n";
                    s.getOutputStream().write(reply.getBytes(StandardCharsets.US_ASCII));
                    s.getOutputStream().write(payload);
                }
                return null;
            });
            new Thread(server).start();
            boolean ok = HostNetwork.publicAccepts("http://127.0.0.1:" + listener.getLocalPort(), "demo");
            server.get();
            return ok;
        }
    }

    private static boolean probe(String status, String body) throws Exception {
        try (ServerSocket listener = new ServerSocket()) {
            listener.bind(new InetSocketAddress("127.0.0.1", 0));
            listener.setSoTimeout(2000);
            FutureTask<Void> server = new FutureTask<>(() -> {
                try (Socket s = listener.accept()) {
                    s.setSoTimeout(2000);
                    BufferedReader r = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.US_ASCII));
                    assertEquals("GET /api/instance HTTP/1.0", r.readLine());
                    assertEquals("Host: phone.test.ts.net", r.readLine());
                    assertEquals("Connection: close", r.readLine());
                    assertEquals("", r.readLine());
                    String reply = "HTTP/1.0 " + status + "\r\nConnection: close\r\n\r\n" + body;
                    s.getOutputStream().write(reply.getBytes(StandardCharsets.US_ASCII));
                }
                return null;
            });
            new Thread(server).start();
            boolean ok = HostNetwork.accepts("127.0.0.1", listener.getLocalPort(), "phone.test.ts.net", "demo");
            server.get();
            return ok;
        }
    }
}
