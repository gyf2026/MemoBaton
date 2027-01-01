package org.memobaton.android;

import android.content.Context;
import android.content.SharedPreferences;

import java.net.URI;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;

/**
 * Persists multi-target configuration ({@code activeTargetId} + {@code targets[]})
 * in {@code SharedPreferences("memobaton_targets_v1")} (reading legacy {@code memophin_targets_v1} fallback) without ever storing raw tokens.
 * Uses a self-contained JSON codec so validation and serialization run cleanly on JVM unit tests.
 */
public final class TargetPrefsStore {
    public static final String PREFS_NAME = "memobaton_targets_v1";
    public static final String LEGACY_PREFS_NAME = "memophin_targets_v1";
    public static final String KEY_CONFIG_JSON = "config_json";

    private static final Set<String> SECRET_KEYS = new java.util.HashSet<>(java.util.Arrays.asList(
            "token",
            "authtoken",
            "auth_token",
            "consoletoken",
            "console_token",
            "recordingtoken",
            "recording_token",
            "accesstoken",
            "access_token",
            "refreshtoken",
            "refresh_token",
            "apikey",
            "api_key",
            "secret",
            "password",
            "bearer",
            "authorization",
            "cookie"
    ));

    public static final class TargetDescriptor {
        public final String id;
        public final String mode;
        public final String runtime;
        public final String baseUrl;
        public final String instanceId;

        public TargetDescriptor(String id, String mode, String runtime, String baseUrl, String instanceId) {
            this.id = id == null ? "" : id;
            this.mode = mode == null ? "" : mode;
            this.runtime = runtime == null ? "" : runtime;
            this.baseUrl = baseUrl == null ? "" : baseUrl;
            this.instanceId = instanceId == null ? "" : instanceId;
        }
    }

    private TargetPrefsStore() {
    }

    public static String load(Context context) {
        if (context == null) return "";
        SharedPreferences prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE);
        String raw = prefs.getString(KEY_CONFIG_JSON, "");
        if (raw == null || raw.trim().isEmpty()) {
            SharedPreferences legacy = context.getSharedPreferences(LEGACY_PREFS_NAME, Context.MODE_PRIVATE);
            raw = legacy.getString(KEY_CONFIG_JSON, "");
        }
        if (raw == null || raw.trim().isEmpty()) {
            return "";
        }
        try {
            return sanitizeConfigJson(raw);
        } catch (IllegalArgumentException e) {
            return "";
        }
    }

    // First pairing only. Re-read after discovery in case the user edited the
    // target while the no-credential probe was in flight.
    @SuppressWarnings("unchecked")
    static synchronized TargetDescriptor bindInstance(Context context, TargetDescriptor expected, String instance) {
        String config = load(context);
        TargetDescriptor current = findTarget(config, expected.id);
        if (current == null || !"remote".equals(current.mode) || !current.baseUrl.equals(expected.baseUrl)
                || !current.instanceId.isEmpty()) return null;
        Map<String, Object> root = parseJsonObject(config);
        for (Map<String, Object> row : (List<Map<String, Object>>) root.get("targets")) {
            if (current.id.equals(row.get("id"))) row.put("instanceId", instance);
        }
        return findTarget(save(context, stringifyJson(root)), current.id);
    }

    public static synchronized String save(Context context, String configJson) {
        if (context == null) return "";
        SharedPreferences prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE);
        if (configJson == null || configJson.trim().isEmpty()) {
            prefs.edit().remove(KEY_CONFIG_JSON).commit();
            return "";
        }
        String sanitized = sanitizeConfigJson(configJson);
        return prefs.edit().putString(KEY_CONFIG_JSON, sanitized).commit() ? sanitized : "";
    }

    public static boolean isSecretKey(String key) {
        if (key == null) return false;
        String lower = key.trim().toLowerCase(Locale.ROOT);
        if (lower.equals("has_token") || lower.equals("hastoken")) return false;
        if (SECRET_KEYS.contains(lower)) return true;
        return lower.endsWith("_token") || lower.endsWith("token");
    }

    public static String sanitizeConfigJson(String rawJson) {
        if (rawJson == null || rawJson.trim().isEmpty()) {
            throw new IllegalArgumentException("target config JSON is empty");
        }
        Object parsed = parseJson(rawJson);
        if (!(parsed instanceof Map<?, ?>)) {
            throw new IllegalArgumentException("target config must be a JSON object");
        }
        @SuppressWarnings("unchecked")
        Map<String, Object> root = (Map<String, Object>) parsed;
        String rawActiveId = asString(root.get("activeTargetId")).trim();

        Object rawTargetsObj = root.get("targets");
        List<Map<String, Object>> targets = new ArrayList<>();
        Map<String, Integer> idToIndex = new LinkedHashMap<>();
        if (rawTargetsObj != null) {
            if (!(rawTargetsObj instanceof List<?>)) {
                throw new IllegalArgumentException("targets must be a JSON array");
            }
            for (Object item : (List<?>) rawTargetsObj) {
                if (!(item instanceof Map<?, ?>)) {
                    continue;
                }
                @SuppressWarnings("unchecked")
                Map<String, Object> entry = sanitizeTarget((Map<String, Object>) item);
                if (entry == null) {
                    continue;
                }
                String id = (String) entry.get("id");
                Integer existingIdx = idToIndex.get(id);
                if (existingIdx != null) {
                    targets.set(existingIdx, entry);
                } else {
                    idToIndex.put(id, targets.size());
                    targets.add(entry);
                }
            }
        }

        String activeTargetId = (!rawActiveId.isEmpty() && idToIndex.containsKey(rawActiveId))
                ? rawActiveId
                : "";

        Map<String, Object> out = new LinkedHashMap<>();
        out.put("activeTargetId", activeTargetId);
        out.put("targets", targets);
        return stringifyJson(out);
    }

    public static TargetDescriptor findActiveTarget(String configJson) {
        if (configJson == null || configJson.trim().isEmpty()) return null;
        try {
            String sanitized = sanitizeConfigJson(configJson);
            @SuppressWarnings("unchecked")
            Map<String, Object> root = (Map<String, Object>) parseJson(sanitized);
            String activeId = asString(root.get("activeTargetId")).trim();
            if (activeId.isEmpty()) return null;
            return findTargetInMap(root, activeId);
        } catch (IllegalArgumentException e) {
            return null;
        }
    }

    public static TargetDescriptor findTarget(String configJson, String targetId) {
        if (configJson == null || configJson.trim().isEmpty() || targetId == null || targetId.trim().isEmpty()) {
            return null;
        }
        try {
            String sanitized = sanitizeConfigJson(configJson);
            @SuppressWarnings("unchecked")
            Map<String, Object> root = (Map<String, Object>) parseJson(sanitized);
            return findTargetInMap(root, targetId.trim());
        } catch (IllegalArgumentException e) {
            return null;
        }
    }

    @SuppressWarnings("unchecked")
    private static TargetDescriptor findTargetInMap(Map<String, Object> root, String targetId) {
        Object targetsObj = root.get("targets");
        if (!(targetsObj instanceof List<?>)) return null;
        for (Object item : (List<?>) targetsObj) {
            if (!(item instanceof Map<?, ?>)) continue;
            Map<String, Object> map = (Map<String, Object>) item;
            String id = asString(map.get("id")).trim();
            if (targetId.equals(id)) {
                String mode = asString(map.get("mode"));
                String runtime = asString(map.get("runtime"));
                String baseUrl = asString(map.get("baseUrl"));
                if (baseUrl.isEmpty()) {
                    baseUrl = asString(map.get("url"));
                }
                String instanceId = asString(map.get("instanceId"));
                return new TargetDescriptor(id, mode, runtime, baseUrl, instanceId);
            }
        }
        return null;
    }

    private static Map<String, Object> sanitizeTarget(Map<String, Object> raw) {
        String id = asString(raw.get("id")).trim();
        if (id.isEmpty()) {
            return null;
        }
        String rawMode = asString(raw.get("mode")).trim().toLowerCase(Locale.ROOT);
        String mode = "local".equals(rawMode) ? "local" : "remote";

        String runtime = "local".equals(mode) ? "rust" : "remote";

        Map<String, Object> out = new LinkedHashMap<>();
        out.put("id", id);
        out.put("mode", mode);
        out.put("runtime", runtime);

        String baseUrl = normalizeBaseUrl(asString(raw.get("baseUrl")));
        if (baseUrl.isEmpty() && raw.containsKey("url")) {
            baseUrl = normalizeBaseUrl(asString(raw.get("url")));
        }
        if (raw.containsKey("baseUrl") || !baseUrl.isEmpty()) {
            out.put("baseUrl", baseUrl);
        }

        String instanceId = asString(raw.get("instanceId")).trim();
        if (instanceId.isEmpty() && raw.containsKey("instance_id")) {
            instanceId = asString(raw.get("instance_id")).trim();
        }
        if (raw.containsKey("instanceId") || raw.containsKey("instance_id") || !instanceId.isEmpty()) {
            out.put("instanceId", instanceId);
        }

        for (Map.Entry<String, Object> entry : raw.entrySet()) {
            String key = entry.getKey();
            if (key == null || key.isEmpty()) continue;
            if ("id".equals(key) || "mode".equals(key) || "runtime".equals(key)
                    || "baseUrl".equals(key) || "url".equals(key)
                    || "instanceId".equals(key) || "instance_id".equals(key)) {
                continue;
            }
            if (isSecretKey(key)) {
                continue;
            }
            out.put(key, stripSecrets(entry.getValue()));
        }
        return out;
    }

    @SuppressWarnings("unchecked")
    private static Object stripSecrets(Object value) {
        if (value instanceof Map<?, ?>) {
            Map<String, Object> cleaned = new LinkedHashMap<>();
            for (Map.Entry<String, Object> entry : ((Map<String, Object>) value).entrySet()) {
                if (entry.getKey() == null || isSecretKey(entry.getKey())) continue;
                cleaned.put(entry.getKey(), stripSecrets(entry.getValue()));
            }
            return cleaned;
        }
        if (value instanceof List<?>) {
            List<Object> cleaned = new ArrayList<>();
            for (Object item : (List<?>) value) {
                cleaned.add(stripSecrets(item));
            }
            return cleaned;
        }
        return value;
    }

    static String normalizeBaseUrl(String raw) {
        String clean = raw == null ? "" : raw.trim().replaceAll("/+$", "");
        if (clean.isEmpty()) return "";
        try {
            URI uri = URI.create(clean);
            String scheme = uri.getScheme();
            String host = uri.getHost();
            if (scheme == null || host == null || uri.getUserInfo() != null
                    || uri.getRawQuery() != null || uri.getRawFragment() != null) return "";
            String lower = scheme.toLowerCase(Locale.ROOT);
            if (!"http".equals(lower) && !"https".equals(lower)) return "";
            return clean;
        } catch (Exception e) {
            return "";
        }
    }

    private static String asString(Object value) {
        return value instanceof String ? (String) value : "";
    }

    // ---- Self-contained RFC 8259 JSON parser/serializer (no android.jar stub dependency) ----

    static Map<String, Object> parseJsonObject(String json) {
        Object parsed = parseJson(json);
        if (!(parsed instanceof Map<?, ?>)) {
            throw new IllegalArgumentException("expected JSON object");
        }
        @SuppressWarnings("unchecked")
        Map<String, Object> map = (Map<String, Object>) parsed;
        return map;
    }

    static Object parseJson(String json) {
        if (json == null) throw new IllegalArgumentException("null JSON");
        JsonParser parser = new JsonParser(json);
        Object value = parser.parseValue();
        parser.skipWhitespace();
        if (!parser.eof()) {
            throw new IllegalArgumentException("trailing JSON content at index " + parser.pos);
        }
        return value;
    }

    static String stringifyJson(Object value) {
        StringBuilder sb = new StringBuilder();
        writeJson(value, sb);
        return sb.toString();
    }

    @SuppressWarnings("unchecked")
    private static void writeJson(Object value, StringBuilder sb) {
        if (value == null) {
            sb.append("null");
        } else if (value instanceof Boolean || value instanceof Number) {
            sb.append(value.toString());
        } else if (value instanceof String) {
            writeJsonString((String) value, sb);
        } else if (value instanceof Map<?, ?>) {
            sb.append('{');
            boolean first = true;
            for (Map.Entry<String, Object> entry : ((Map<String, Object>) value).entrySet()) {
                if (!first) sb.append(',');
                first = false;
                writeJsonString(entry.getKey(), sb);
                sb.append(':');
                writeJson(entry.getValue(), sb);
            }
            sb.append('}');
        } else if (value instanceof List<?>) {
            sb.append('[');
            boolean first = true;
            for (Object item : (List<?>) value) {
                if (!first) sb.append(',');
                first = false;
                writeJson(item, sb);
            }
            sb.append(']');
        } else {
            writeJsonString(value.toString(), sb);
        }
    }

    private static void writeJsonString(String s, StringBuilder sb) {
        sb.append('"');
        for (int i = 0; i < s.length(); i++) {
            char c = s.charAt(i);
            switch (c) {
                case '"':
                    sb.append("\\\"");
                    break;
                case '\\':
                    sb.append("\\\\");
                    break;
                case '\b':
                    sb.append("\\b");
                    break;
                case '\f':
                    sb.append("\\f");
                    break;
                case '\n':
                    sb.append("\\n");
                    break;
                case '\r':
                    sb.append("\\r");
                    break;
                case '\t':
                    sb.append("\\t");
                    break;
                default:
                    if (c < 0x20) {
                        sb.append(String.format(Locale.US, "\\u%04x", (int) c));
                    } else {
                        sb.append(c);
                    }
            }
        }
        sb.append('"');
    }

    private static final class JsonParser {
        private final String s;
        private int pos;

        JsonParser(String s) {
            this.s = s;
        }

        boolean eof() {
            return pos >= s.length();
        }

        void skipWhitespace() {
            while (pos < s.length()) {
                char c = s.charAt(pos);
                if (c == ' ' || c == '\t' || c == '\r' || c == '\n') {
                    pos++;
                } else {
                    break;
                }
            }
        }

        Object parseValue() {
            skipWhitespace();
            if (eof()) throw new IllegalArgumentException("unexpected end of JSON");
            char c = s.charAt(pos);
            if (c == '{') return parseObject();
            if (c == '[') return parseArray();
            if (c == '"') return parseString();
            if (c == 't') return parseLiteral("true", Boolean.TRUE);
            if (c == 'f') return parseLiteral("false", Boolean.FALSE);
            if (c == 'n') return parseLiteral("null", null);
            if (c == '-' || (c >= '0' && c <= '9')) return parseNumber();
            throw new IllegalArgumentException("unexpected char '" + c + "' at index " + pos);
        }

        private Map<String, Object> parseObject() {
            expect('{');
            Map<String, Object> map = new LinkedHashMap<>();
            skipWhitespace();
            if (tryConsume('}')) return map;
            while (true) {
                skipWhitespace();
                String key = parseString();
                skipWhitespace();
                expect(':');
                Object val = parseValue();
                map.put(key, val);
                skipWhitespace();
                if (tryConsume('}')) return map;
                expect(',');
            }
        }

        private List<Object> parseArray() {
            expect('[');
            List<Object> list = new ArrayList<>();
            skipWhitespace();
            if (tryConsume(']')) return list;
            while (true) {
                list.add(parseValue());
                skipWhitespace();
                if (tryConsume(']')) return list;
                expect(',');
            }
        }

        private String parseString() {
            expect('"');
            StringBuilder sb = new StringBuilder();
            while (!eof()) {
                char c = s.charAt(pos++);
                if (c == '"') return sb.toString();
                if (c == '\\') {
                    if (eof()) throw new IllegalArgumentException("unterminated escape");
                    char esc = s.charAt(pos++);
                    switch (esc) {
                        case '"':
                            sb.append('"');
                            break;
                        case '\\':
                            sb.append('\\');
                            break;
                        case '/':
                            sb.append('/');
                            break;
                        case 'b':
                            sb.append('\b');
                            break;
                        case 'f':
                            sb.append('\f');
                            break;
                        case 'n':
                            sb.append('\n');
                            break;
                        case 'r':
                            sb.append('\r');
                            break;
                        case 't':
                            sb.append('\t');
                            break;
                        case 'u':
                            if (pos + 4 > s.length()) {
                                throw new IllegalArgumentException("invalid unicode escape");
                            }
                            String hex = s.substring(pos, pos + 4);
                            sb.append((char) Integer.parseInt(hex, 16));
                            pos += 4;
                            break;
                        default:
                            throw new IllegalArgumentException("invalid escape \\" + esc);
                    }
                } else {
                    sb.append(c);
                }
            }
            throw new IllegalArgumentException("unterminated string");
        }

        private Object parseLiteral(String literal, Object value) {
            if (s.startsWith(literal, pos)) {
                pos += literal.length();
                return value;
            }
            throw new IllegalArgumentException("expected " + literal + " at index " + pos);
        }

        private Number parseNumber() {
            int start = pos;
            if (tryConsume('-')) {
                // optional minus
            }
            if (eof()) throw new IllegalArgumentException("invalid number");
            while (!eof() && s.charAt(pos) >= '0' && s.charAt(pos) <= '9') pos++;
            boolean isFloat = false;
            if (!eof() && s.charAt(pos) == '.') {
                isFloat = true;
                pos++;
                while (!eof() && s.charAt(pos) >= '0' && s.charAt(pos) <= '9') pos++;
            }
            if (!eof() && (s.charAt(pos) == 'e' || s.charAt(pos) == 'E')) {
                isFloat = true;
                pos++;
                if (!eof() && (s.charAt(pos) == '+' || s.charAt(pos) == '-')) pos++;
                while (!eof() && s.charAt(pos) >= '0' && s.charAt(pos) <= '9') pos++;
            }
            String token = s.substring(start, pos);
            try {
                if (isFloat) {
                    return Double.parseDouble(token);
                }
                return Long.parseLong(token);
            } catch (NumberFormatException e) {
                throw new IllegalArgumentException("invalid number: " + token, e);
            }
        }

        private void expect(char expected) {
            if (eof() || s.charAt(pos) != expected) {
                throw new IllegalArgumentException("expected '" + expected + "' at index " + pos);
            }
            pos++;
        }

        private boolean tryConsume(char expected) {
            if (!eof() && s.charAt(pos) == expected) {
                pos++;
                return true;
            }
            return false;
        }
    }

    static List<String> emptyList() {
        return Collections.emptyList();
    }
}
