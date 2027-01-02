package org.memobaton.android;

import java.io.ByteArrayOutputStream;
import java.io.Closeable;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Locale;

/**
 * Minimal loopback-only authenticated HTTP control bridge matching the exact
 * MEMOBATON_DESKTOP_CONTROL_URL / MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE contract
 * already consumed by memobaton-server for live capture status and opted-in
 * remote start/pause/stop recording control.
 */
final class LocalHostControlServer implements Closeable {
    interface Delegate {
        StatusSnapshot readStatus();
        ControlResult handleRecordAction(String action);
    }

    static final class StatusSnapshot {
        final boolean capturing;
        final String state;
        final int pendingQueue;

        StatusSnapshot(boolean capturing, String state, int pendingQueue) {
            this.capturing = capturing;
            this.state = state == null ? "idle" : state;
            this.pendingQueue = Math.max(0, pendingQueue);
        }
    }

    static final class ControlResult {
        final int statusCode;
        final boolean ok;
        final String code;
        final String message;

        private ControlResult(int statusCode, boolean ok, String code, String message) {
            this.statusCode = statusCode;
            this.ok = ok;
            this.code = code;
            this.message = message;
        }

        static ControlResult ok(String action) {
            return new ControlResult(200, true, action, "");
        }

        static ControlResult error(int statusCode, String code, String message) {
            return new ControlResult(statusCode, false, code, message);
        }
    }

    private static final int MAX_BODY_BYTES = 4096;
    private static final int MAX_HEADERS = 64;
    private static final SecureRandom RANDOM = new SecureRandom();

    private final File tokenFile;
    private final byte[] expectedAuthBytes;
    private final Delegate delegate;
    private final ServerSocket serverSocket;
    private final Thread acceptThread;
    private volatile boolean closed;

    LocalHostControlServer(File tokenFile, Delegate delegate) throws IOException {
        if (tokenFile == null || delegate == null) {
            throw new IllegalArgumentException("tokenFile and delegate are required");
        }
        this.tokenFile = tokenFile;
        this.delegate = delegate;
        String token = mintHexToken(32);
        this.expectedAuthBytes = ("Bearer " + token).getBytes(StandardCharsets.UTF_8);
        writeOwnerOnlyToken(tokenFile, token);

        ServerSocket ss;
        try {
            ss = new ServerSocket(0, 8, InetAddress.getByName("127.0.0.1"));
        } catch (IOException e) {
            deleteQuietly(tokenFile);
            throw e;
        }
        this.serverSocket = ss;
        this.acceptThread = new Thread(this::acceptLoop, "memobaton-local-control");
        this.acceptThread.setDaemon(true);
        this.acceptThread.start();
    }

    String baseUrl() {
        return "http://127.0.0.1:" + serverSocket.getLocalPort();
    }

    File tokenFile() {
        return tokenFile;
    }

    int port() {
        return serverSocket.getLocalPort();
    }

    @Override
    public void close() {
        closed = true;
        try {
            serverSocket.close();
        } catch (IOException ignored) {
        }
        acceptThread.interrupt();
        deleteQuietly(tokenFile);
    }

    private void acceptLoop() {
        while (!closed) {
            try {
                Socket client = serverSocket.accept();
                client.setSoTimeout(3000);
                try {
                    handleConnection(client);
                } finally {
                    try {
                        client.close();
                    } catch (IOException ignored) {
                    }
                }
            } catch (IOException e) {
                if (closed) break;
            }
        }
    }

    private void handleConnection(Socket client) throws IOException {
        InputStream in = client.getInputStream();
        OutputStream out = client.getOutputStream();
        String requestLine = readLine(in, 1024);
        if (requestLine == null || requestLine.isEmpty()) return;

        String[] parts = requestLine.split(" ");
        if (parts.length < 2) {
            writeJson(out, 400, "{\"ok\":false,\"error\":\"bad_request\"}");
            return;
        }
        String method = parts[0].trim().toUpperCase(Locale.ROOT);
        String rawPath = parts[1].trim();
        int qIdx = rawPath.indexOf('?');
        String path = qIdx >= 0 ? rawPath.substring(0, qIdx) : rawPath;

        String authHeader = "";
        int contentLength = 0;
        for (int i = 0; i < MAX_HEADERS; i++) {
            String line = readLine(in, 2048);
            if (line == null || line.isEmpty()) break;
            int colon = line.indexOf(':');
            if (colon <= 0) continue;
            String name = line.substring(0, colon).trim().toLowerCase(Locale.ROOT);
            String value = line.substring(colon + 1).trim();
            if ("authorization".equals(name)) {
                authHeader = value;
            } else if ("content-length".equals(name)) {
                try {
                    contentLength = Math.max(0, Integer.parseInt(value));
                } catch (NumberFormatException e) {
                    writeJson(out, 400, "{\"ok\":false,\"error\":\"bad_content_length\"}");
                    return;
                }
            }
        }

        if (!isAuthorized(authHeader)) {
            writeJson(out, 401, "{\"ok\":false,\"error\":\"unauthorized\"}");
            return;
        }

        if ("GET".equals(method) && "/control/status".equals(path)) {
            StatusSnapshot snap = delegate.readStatus();
            String body = "{\"ok\":true,\"snapshot\":{\"recording\":{\"active\":"
                    + snap.capturing
                    + ",\"state\":\"" + escapeJson(snap.state) + "\"},\"queue\":{\"pending\":"
                    + snap.pendingQueue + "}}}";
            writeJson(out, 200, body);
            return;
        }

        if ("POST".equals(method) && "/control/record".equals(path)) {
            if (contentLength > MAX_BODY_BYTES) {
                writeJson(out, 413, "{\"ok\":false,\"error\":\"payload_too_large\"}");
                return;
            }
            byte[] buf = readExact(in, contentLength);
            String action = extractActionField(new String(buf, StandardCharsets.UTF_8));
            if (action == null) {
                writeJson(out, 400, "{\"ok\":false,\"error\":\"invalid_json\"}");
                return;
            }
            if (!"start".equals(action) && !"pause".equals(action) && !"stop".equals(action)) {
                writeJson(out, 400, "{\"ok\":false,\"error\":\"invalid_action\"}");
                return;
            }
            ControlResult result = delegate.handleRecordAction(action);
            if (result.ok) {
                writeJson(out, result.statusCode,
                        "{\"ok\":true,\"action\":\"" + escapeJson(action) + "\"}");
            } else {
                writeJson(out, result.statusCode,
                        "{\"ok\":false,\"code\":\"" + escapeJson(result.code)
                                + "\",\"error\":\"" + escapeJson(result.message) + "\"}");
            }
            return;
        }

        writeJson(out, 404, "{\"ok\":false,\"error\":\"not_found\"}");
    }

    private boolean isAuthorized(String authHeader) {
        if (authHeader == null || authHeader.isEmpty()) return false;
        byte[] supplied = authHeader.getBytes(StandardCharsets.UTF_8);
        return MessageDigest.isEqual(expectedAuthBytes, supplied);
    }

    private static String readLine(InputStream in, int maxLen) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        int prev = -1;
        while (out.size() < maxLen) {
            int b = in.read();
            if (b < 0) break;
            if (b == '\n') {
                byte[] arr = out.toByteArray();
                int len = (prev == '\r' && arr.length > 0) ? arr.length - 1 : arr.length;
                return new String(arr, 0, len, StandardCharsets.UTF_8);
            }
            out.write(b);
            prev = b;
        }
        if (out.size() == 0) return null;
        return out.toString(StandardCharsets.UTF_8.name());
    }

    private static byte[] readExact(InputStream in, int length) throws IOException {
        byte[] out = new byte[length];
        int pos = 0;
        while (pos < length) {
            int n = in.read(out, pos, length - pos);
            if (n < 0) break;
            pos += n;
        }
        if (pos == length) return out;
        byte[] trimmed = new byte[pos];
        System.arraycopy(out, 0, trimmed, 0, pos);
        return trimmed;
    }

    private static void writeJson(OutputStream out, int status, String json) throws IOException {
        String reason = status == 200 ? "OK"
                : status == 400 ? "Bad Request"
                : status == 401 ? "Unauthorized"
                : status == 404 ? "Not Found"
                : status == 412 ? "Precondition Failed"
                : status == 413 ? "Payload Too Large"
                : "Error";
        byte[] body = json.getBytes(StandardCharsets.UTF_8);
        String header = "HTTP/1.1 " + status + " " + reason + "\r\n"
                + "Content-Type: application/json; charset=utf-8\r\n"
                + "Cache-Control: no-store\r\n"
                + "Content-Length: " + body.length + "\r\n"
                + "Connection: close\r\n\r\n";
        out.write(header.getBytes(StandardCharsets.UTF_8));
        out.write(body);
        out.flush();
    }

    private static String extractActionField(String body) {
        if (body == null) return null;
        String trimmed = body.trim();
        if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return null;
        java.util.regex.Matcher m = java.util.regex.Pattern
                .compile("\"action\"\\s*:\\s*\"([^\"]*)\"")
                .matcher(trimmed);
        if (!m.find()) return "";
        return m.group(1).trim().toLowerCase(Locale.ROOT);
    }

    private static String escapeJson(String s) {
        if (s == null) return "";
        StringBuilder sb = new StringBuilder(s.length());
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '\\': sb.append("\\\\"); break;
                case '"': sb.append("\\\""); break;
                case '\n': sb.append("\\n"); break;
                case '\r': sb.append("\\r"); break;
                case '\t': sb.append("\\t"); break;
                default:
                    if (c < 0x20) sb.append(String.format(Locale.ROOT, "\\u%04x", (int) c));
                    else sb.append(c);
            }
        }
        return sb.toString();
    }

    private static String mintHexToken(int numBytes) {
        byte[] raw = new byte[numBytes];
        RANDOM.nextBytes(raw);
        StringBuilder sb = new StringBuilder(numBytes * 2);
        for (byte b : raw) {
            sb.append(String.format(Locale.ROOT, "%02x", b & 0xff));
        }
        return sb.toString();
    }

    private static void writeOwnerOnlyToken(File file, String token) throws IOException {
        File parent = file.getParentFile();
        if (parent != null && !parent.isDirectory() && !parent.mkdirs()) {
            throw new IOException("failed to create token dir: " + parent);
        }
        try (FileOutputStream fos = new FileOutputStream(file)) {
            fos.write(token.getBytes(StandardCharsets.UTF_8));
            fos.flush();
        }
        file.setReadable(false, false);
        file.setReadable(true, true);
        file.setWritable(false, false);
        file.setWritable(true, true);
        file.setExecutable(false, false);
    }

    private static void deleteQuietly(File file) {
        if (file != null && file.exists()) {
            //noinspection ResultOfMethodCallIgnored
            file.delete();
        }
    }
}
