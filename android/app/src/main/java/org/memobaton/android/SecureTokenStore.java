package org.memobaton.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.util.Base64;
import java.util.Locale;
import java.util.regex.Pattern;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Per-target secret storage encrypted with Android Keystore AES-256-GCM.
 * Never logs token values, plaintext, or ciphertext.
 */
public final class SecureTokenStore {
    public static final String PREFS_NAME = "memobaton_secure_tokens";
    public static final String LEGACY_PREFS_NAME = "memophin_secure_tokens";
    public static final String KEY_ALIAS = "memobaton_token_aes_gcm_v1";
    public static final String LEGACY_KEY_ALIAS = "memophin_token_aes_gcm_v1";

    private static final String TAG = "MemoBatonTokenStore";
    private static final String KEYSTORE_PROVIDER = "AndroidKeyStore";
    private static final String CIPHER_TRANSFORM = "AES/GCM/NoPadding";
    private static final int GCM_TAG_BITS = 128;
    private static final int AES_KEY_BITS = 256;
    private static final String FORMAT_PREFIX = "v1:";
    private static final String REMOTE_KEY_PREFIX = "remote_v2_";
    private static final String USER_KEY_PREFIX = "tok_v1_";
    private static final String INTERNAL_KEY_PREFIX = "sys_v1_";
    private static final Pattern TOKEN_REDACT_PATTERN = Pattern.compile("lk_[A-Za-z0-9_-]+");

    private static volatile SecureTokenStore sInstance;

    public interface TokenCipher {
        String encrypt(String plaintext) throws Exception;

        String decrypt(String encoded) throws Exception;
    }

    public interface KeyValueStore {
        String getString(String key);

        void putString(String key, String value);

        void remove(String key);
    }

    private final KeyValueStore store;
    private final TokenCipher cipher;

    public SecureTokenStore(KeyValueStore store, TokenCipher cipher) {
        if (store == null || cipher == null) {
            throw new IllegalArgumentException("store and cipher are required");
        }
        this.store = store;
        this.cipher = cipher;
    }

    public static SecureTokenStore get(Context context) {
        SecureTokenStore existing = sInstance;
        if (existing != null) {
            return existing;
        }
        synchronized (SecureTokenStore.class) {
            if (sInstance == null) {
                Context app = context.getApplicationContext();
                SharedPreferences prefs = app.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE);
                SharedPreferences legacyPrefs = app.getSharedPreferences(LEGACY_PREFS_NAME, Context.MODE_PRIVATE);
                sInstance = new SecureTokenStore(
                        new SharedPrefsKeyValueStore(prefs, legacyPrefs),
                        new AndroidKeystoreCipher()
                );
            }
            return sInstance;
        }
    }

    static String credentialId(String token) {
        return token == null || token.trim().isEmpty() ? "" : sha256Hex("recording:" + token.trim());
    }

    // Store one encrypted binding per target. Retargeting the same id must
    // never revive a token supplied for a previous URL or server instance.
    synchronized boolean putRemote(TargetPrefsStore.TargetDescriptor target, String token) {
        if (target == null || !"remote".equals(target.mode) || target.id.isEmpty() || target.baseUrl.isEmpty()
                || target.instanceId.isEmpty() || token == null || token.trim().isEmpty()) return false;
        String envelope = sha256Hex(target.id) + "\n" + sha256Hex(target.baseUrl) + "\n"
                + target.instanceId + "\n" + token.trim();
        return putScoped(REMOTE_KEY_PREFIX, target.id, envelope)
                && envelope.equals(getScoped(REMOTE_KEY_PREFIX, target.id));
    }

    synchronized String getRemote(TargetPrefsStore.TargetDescriptor target) {
        if (target == null || !"remote".equals(target.mode) || target.id.isEmpty() || target.baseUrl.isEmpty()
                || target.instanceId.isEmpty()) return "";
        String envelope = getScoped(REMOTE_KEY_PREFIX, target.id);
        String prefix = sha256Hex(target.id) + "\n" + sha256Hex(target.baseUrl) + "\n" + target.instanceId + "\n";
        return envelope.startsWith(prefix) ? envelope.substring(prefix.length()) : "";
    }

    synchronized void clearRemote(String targetId) {
        removeScoped(REMOTE_KEY_PREFIX, targetId);
        remove(targetId);
    }

    // The old global value has no trustworthy target. Preserve it encrypted
    // for recovery only. It is never consulted for requests or pairing.
    synchronized void quarantineLegacyToken(SharedPreferences prefs) {
        String old = prefs.getString(MemoBatonHostService.PREF_TOKEN, "");
        if (old == null || old.isEmpty()) return;
        String slot = "unbound_" + credentialId(old);
        if (putInternal(slot, old) && old.trim().equals(getInternal(slot))) {
            prefs.edit().remove(MemoBatonHostService.PREF_TOKEN).commit();
        }
    }

    public String get(String targetId) {
        return getScoped(USER_KEY_PREFIX, targetId);
    }

    public boolean put(String targetId, String token) {
        return putScoped(USER_KEY_PREFIX, targetId, token);
    }

    public void remove(String targetId) {
        removeScoped(USER_KEY_PREFIX, targetId);
    }

    public boolean contains(String targetId) {
        String key = storageKey(USER_KEY_PREFIX, targetId);
        if (key == null) return false;
        String encoded = store.getString(key);
        return encoded != null && !encoded.isEmpty();
    }

    public String getInternal(String slot) {
        return getScoped(INTERNAL_KEY_PREFIX, slot);
    }

    public boolean putInternal(String slot, String token) {
        return putScoped(INTERNAL_KEY_PREFIX, slot, token);
    }

    public void removeInternal(String slot) {
        removeScoped(INTERNAL_KEY_PREFIX, slot);
    }

    private synchronized String getScoped(String prefix, String id) {
        String key = storageKey(prefix, id);
        if (key == null) return "";
        String encoded = store.getString(key);
        if (encoded == null || encoded.isEmpty()) return "";
        try {
            String plaintext = cipher.decrypt(encoded);
            return plaintext == null ? "" : plaintext.trim();
        } catch (Throwable e) {
            safeLogWarn("failed to decrypt stored token (" + e.getClass().getSimpleName() + ")");
            return "";
        }
    }

    private synchronized boolean putScoped(String prefix, String id, String token) {
        String key = storageKey(prefix, id);
        if (key == null) return false;
        String clean = token == null ? "" : token.trim();
        if (clean.isEmpty()) {
            store.remove(key);
            return true;
        }
        try {
            String encoded = cipher.encrypt(clean);
            if (encoded == null || encoded.isEmpty()) {
                return false;
            }
            store.putString(key, encoded);
            return true;
        } catch (Throwable e) {
            safeLogWarn("failed to encrypt token (" + e.getClass().getSimpleName() + ")");
            return false;
        }
    }

    private synchronized void removeScoped(String prefix, String id) {
        String key = storageKey(prefix, id);
        if (key == null) return;
        store.remove(key);
    }

    static String storageKey(String prefix, String rawId) {
        if (rawId == null) return null;
        String trimmed = rawId.trim();
        if (trimmed.isEmpty()) return null;
        return prefix + sha256Hex(trimmed);
    }

    static String encryptWithKey(SecretKey key, String plaintext) throws Exception {
        Cipher c = Cipher.getInstance(CIPHER_TRANSFORM);
        c.init(Cipher.ENCRYPT_MODE, key);
        byte[] iv = c.getIV();
        byte[] ciphertext = c.doFinal(plaintext.getBytes(StandardCharsets.UTF_8));
        Base64.Encoder encoder = Base64.getEncoder();
        return FORMAT_PREFIX + encoder.encodeToString(iv) + ":" + encoder.encodeToString(ciphertext);
    }

    static String decryptWithKey(SecretKey key, String encoded) throws Exception {
        if (encoded == null || !encoded.startsWith(FORMAT_PREFIX)) {
            throw new IllegalArgumentException("unsupported token envelope");
        }
        String body = encoded.substring(FORMAT_PREFIX.length());
        int sep = body.indexOf(':');
        if (sep <= 0 || sep >= body.length() - 1) {
            throw new IllegalArgumentException("malformed token envelope");
        }
        Base64.Decoder decoder = Base64.getDecoder();
        byte[] iv = decoder.decode(body.substring(0, sep));
        byte[] ciphertext = decoder.decode(body.substring(sep + 1));
        Cipher c = Cipher.getInstance(CIPHER_TRANSFORM);
        c.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(GCM_TAG_BITS, iv));
        byte[] plaintext = c.doFinal(ciphertext);
        return new String(plaintext, StandardCharsets.UTF_8);
    }

    public static String redactTokens(String message) {
        if (message == null || message.isEmpty()) return "";
        return TOKEN_REDACT_PATTERN.matcher(message).replaceAll("lk_[REDACTED]");
    }

    private static String sha256Hex(String value) {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            byte[] digest = md.digest(value.getBytes(StandardCharsets.UTF_8));
            StringBuilder sb = new StringBuilder(digest.length * 2);
            for (byte b : digest) {
                sb.append(String.format(Locale.US, "%02x", b & 0xFF));
            }
            return sb.toString();
        } catch (Exception e) {
            throw new IllegalStateException("SHA-256 unavailable", e);
        }
    }

    private static void safeLogWarn(String msg) {
        try {
            Log.w(TAG, msg);
        } catch (Throwable ignored) {
            // Ignored in JVM unit tests where android.util.Log is stubbed.
        }
    }

    private static final class SharedPrefsKeyValueStore implements KeyValueStore {
        private final SharedPreferences prefs;
        private final SharedPreferences legacyPrefs;

        SharedPrefsKeyValueStore(SharedPreferences prefs, SharedPreferences legacyPrefs) {
            this.prefs = prefs;
            this.legacyPrefs = legacyPrefs;
        }

        @Override
        public String getString(String key) {
            String value = prefs.getString(key, null);
            if (value != null) return value;
            return legacyPrefs == null ? null : legacyPrefs.getString(key, null);
        }

        @Override
        public void putString(String key, String value) {
            if (!prefs.edit().putString(key, value).commit()) throw new IllegalStateException("凭据写入失败");
        }

        @Override
        public void remove(String key) {
            prefs.edit().remove(key).commit();
            if (legacyPrefs != null) {
                legacyPrefs.edit().remove(key).commit();
            }
        }
    }

    private static final class AndroidKeystoreCipher implements TokenCipher {
        private static synchronized SecretKey getOrCreateKey() throws Exception {
            KeyStore ks = KeyStore.getInstance(KEYSTORE_PROVIDER);
            ks.load(null);
            if (ks.containsAlias(KEY_ALIAS)) {
                KeyStore.Entry entry = ks.getEntry(KEY_ALIAS, null);
                if (entry instanceof KeyStore.SecretKeyEntry) {
                    return ((KeyStore.SecretKeyEntry) entry).getSecretKey();
                }
                throw new IllegalStateException("Keystore entry exists for " + KEY_ALIAS + " but is unavailable");
            }
            KeyGenerator gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE_PROVIDER);
            KeyGenParameterSpec spec = new KeyGenParameterSpec.Builder(
                    KEY_ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT
            )
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(AES_KEY_BITS)
                    .setRandomizedEncryptionRequired(true)
                    .build();
            gen.init(spec);
            return gen.generateKey();
        }

        private static synchronized SecretKey getExistingKeyOrNull(String alias) throws Exception {
            KeyStore ks = KeyStore.getInstance(KEYSTORE_PROVIDER);
            ks.load(null);
            if (!ks.containsAlias(alias)) return null;
            KeyStore.Entry entry = ks.getEntry(alias, null);
            if (entry instanceof KeyStore.SecretKeyEntry) {
                return ((KeyStore.SecretKeyEntry) entry).getSecretKey();
            }
            return null;
        }

        @Override
        public String encrypt(String plaintext) throws Exception {
            return encryptWithKey(getOrCreateKey(), plaintext);
        }

        @Override
        public String decrypt(String encoded) throws Exception {
            Exception primaryError = null;
            try {
                SecretKey primaryKey = getExistingKeyOrNull(KEY_ALIAS);
                if (primaryKey == null) {
                    throw new IllegalStateException("Keystore key missing: " + KEY_ALIAS);
                }
                return decryptWithKey(primaryKey, encoded);
            } catch (Exception e) {
                primaryError = e;
            }
            SecretKey legacyKey = getExistingKeyOrNull(LEGACY_KEY_ALIAS);
            if (legacyKey != null) {
                return decryptWithKey(legacyKey, encoded);
            }
            throw primaryError;
        }
    }
}
