package org.memobaton.android;

import java.io.File;

/**
 * Shared model directory path constants for the embedded Memo Core.
 * Actual ASR/VAD/speaker inference runs inside `libmemobaton_rust_server.so`.
 */
public final class NativeAudioRuntime {
    public static final String DEFAULT_MODEL_SUBDIR = "memobaton-core/models/asr/zh14m";
    public static final String LEGACY_MODEL_SUBDIR = "memophin-core/models/asr/zh14m";
    public static final String DEFAULT_SPEAKER_SUBDIR = "memobaton-core/models/speaker";
    public static final String LEGACY_SPEAKER_SUBDIR = "memophin-core/models/speaker";
    public static final String DEFAULT_SPEAKER_FILENAME =
            "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";

    private NativeAudioRuntime() { }

    public static String defaultModelDir(File filesDir) {
        File primary = new File(filesDir, DEFAULT_MODEL_SUBDIR);
        File legacy = new File(filesDir, LEGACY_MODEL_SUBDIR);
        if (!primary.exists() && legacy.exists()) {
            return legacy.getAbsolutePath();
        }
        return primary.getAbsolutePath();
    }

    public static String defaultSpeakerModelPath(File filesDir) {
        File primary = new File(filesDir, DEFAULT_SPEAKER_SUBDIR + "/" + DEFAULT_SPEAKER_FILENAME);
        File legacy = new File(filesDir, LEGACY_SPEAKER_SUBDIR + "/" + DEFAULT_SPEAKER_FILENAME);
        if (!primary.exists() && legacy.exists()) {
            return legacy.getAbsolutePath();
        }
        return primary.getAbsolutePath();
    }

    public static void release() {
        // No Java-side inference runtime is held; lifecycle is owned by the Memo Core process.
    }
}
