package org.memobaton.android;

import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.AudioTrack;
import android.media.MediaRecorder;

import org.json.JSONObject;

import java.util.Arrays;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Foreground-only voice enrollment. Raw sample data never enters JS, disk or the recording queue. */
final class VoiceSampleSession {
    private static final int RATE = 16000;
    private static final int MAX_BYTES = RATE * 2 * 120;
    private final Context context;
    private final ExecutorService worker = Executors.newSingleThreadExecutor();
    private String state = "idle";
    private String error = "";
    private String pending = "";
    private String clipId;
    private String credentialId;
    private TargetPrefsStore.TargetDescriptor target;
    private volatile int epoch;
    private volatile boolean stop;
    private volatile int size;
    private byte[] sample;

    VoiceSampleSession(Context context) {
        this.context = context;
    }

    private String token(TargetPrefsStore.TargetDescriptor bound) {
        TargetPrefsStore.TargetDescriptor active = TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(context));
        if (active == null || !active.id.equals(bound.id) || !active.mode.equals(bound.mode)
                || !active.baseUrl.equals(bound.baseUrl) || !active.instanceId.equals(bound.instanceId)) return "";
        if ("local".equals(active.mode)) {
            if (!MemoBatonHostService.LOOPBACK_URL.equals(active.baseUrl)
                    || !active.instanceId.equals(MemoBatonHostService.getRustInstanceId(context))) return "";
            return MemoBatonHostService.getRustLocalRecordingToken(context);
        }
        return SecureTokenStore.get(context).getRemote(active);
    }

    synchronized boolean isUsingMic() {
        return "recording".equals(state);
    }

    synchronized void background() {
        if (isUsingMic()) stop = true;
        if ("playing".equals(state)) {
            epoch++;
            state = "ready";
        }
    }

    synchronized void close() {
        discard();
        worker.shutdownNow();
    }

    synchronized void targetChanged(String id, String instance) {
        if (target != null && (!target.id.equals(id) || !target.instanceId.equals(instance))) discard();
    }

    private void discard() {
        epoch++;
        stop = true;
        state = "idle";
        target = null;
        sample = null;
        size = 0;
        pending = error = "";
    }

    synchronized String command(String action, String id, String instance, boolean foreground) {
        if (worker.isShutdown()) return "";
        if (target != null && (!target.id.equals(id) || !target.instanceId.equals(instance))) {
            return "{\"state\":\"error\",\"elapsed_ms\":0,\"error\":" + JSONObject.quote(NativeStrings.get(context, R.string.voice_target)) + "}";
        }
        if ("discard".equals(action)) {
            discard();
        } else if ("stop".equals(action) && isUsingMic()) {
            stop = true;
        } else if ("start".equals(action) && foreground && !isUsingMic() && !"uploading".equals(state)) {
            discard();
            target = TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(context));
            if (target == null || !target.id.equals(id) || target.instanceId.isEmpty()
                    || !target.instanceId.equals(instance) || (credentialId = SecureTokenStore.credentialId(token(target))).isEmpty()) {
                target = null;
                error = NativeStrings.get(context, R.string.voice_auth);
                state = "error";
            } else if (MemoBatonHostService.isRecorderSessionActive()) {
                error = NativeStrings.get(context, R.string.voice_stop);
                state = "error";
            } else {
                clipId = UUID.randomUUID().toString().replace("-", "").substring(0, 24);
                state = "recording";
                stop = false;
                int ticket = epoch;
                worker.execute(() -> record(ticket));
            }
        } else if ("ready".equals(state) && foreground) {
            int ticket = epoch;
            byte[] pcm = sample;
            if ("play".equals(action)) {
                state = "playing";
                error = "";
                worker.execute(() -> play(ticket, pcm));
            } else if ("upload".equals(action)) {
                state = "uploading";
                error = "";
                String idAtCapture = clipId;
                String key = credentialId;
                TargetPrefsStore.TargetDescriptor bound = target;
                worker.execute(() -> submit(ticket, pcm, idAtCapture, key, bound));
            }
        }
        try {
            JSONObject result = new JSONObject().put("state", state).put("elapsed_ms", size / 32);
            if (!error.isEmpty()) result.put("error", error);
            if (!pending.isEmpty()) result.put("pending_id", pending);
            return result.toString();
        } catch (Exception e) {
            return "";
        }
    }

    private void record(int ticket) {
        AudioRecord mic = null;
        boolean notified = false;
        byte[] buffer = new byte[MAX_BYTES];
        try {
            if (epoch != ticket || stop) throw new IllegalStateException();
            if (context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO)
                    != android.content.pm.PackageManager.PERMISSION_GRANTED) throw new SecurityException();
            int min = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            if (min <= 0) throw new IllegalStateException();
            mic = new AudioRecord(MediaRecorder.AudioSource.MIC, RATE, AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT, Math.max(min * 2, 8192));
            mic.startRecording();
            if (mic.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) throw new IllegalStateException();
            int count = 0;
            while (ticket == epoch && !stop && count < MAX_BYTES) {
                int n = mic.read(buffer, count, Math.min(3200, MAX_BYTES - count));
                if (n <= 0) throw new IllegalStateException();
                if (count == 0 && !ContinuousRecorder.systemMuted(mic,
                        context.getSystemService(android.media.AudioManager.class))) {
                    MemoBatonHostService.showVoiceSample(context, true);
                    notified = true;
                }
                count += n;
                synchronized (this) {
                    if (ticket != epoch) return;
                    size = count;
                }
            }
            synchronized (this) {
                if (ticket != epoch) return;
                if (size < RATE * 6) {
                    state = "error";
                    error = NativeStrings.get(context, R.string.voice_short);
                } else if (ContinuousRecorder.allZero(buffer, size) || ContinuousRecorder.systemMuted(mic,
                        context.getSystemService(android.media.AudioManager.class))) {
                    state = "error";
                    error = NativeStrings.get(context, R.string.voice_silent);
                } else {
                    sample = Arrays.copyOf(buffer, size);
                    state = "ready";
                }
            }
        } catch (RuntimeException failure) {
            synchronized (this) {
                if (ticket != epoch) return;
                state = "error";
                error = NativeStrings.get(context, R.string.voice_failed);
            }
        } finally {
            if (notified) MemoBatonHostService.showVoiceSample(context, false);
            if (mic != null) mic.release();
            Arrays.fill(buffer, (byte) 0);
        }
    }

    private void play(int ticket, byte[] pcm) {
        AudioTrack output = null;
        try {
            if (epoch != ticket) return;
            output = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build())
                    .setAudioFormat(new AudioFormat.Builder().setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                            .setSampleRate(RATE).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
                    .setTransferMode(AudioTrack.MODE_STREAM).build();
            output.play();
            int offset = 0;
            while (ticket == epoch && offset < pcm.length) {
                int n = output.write(pcm, offset, Math.min(3200, pcm.length - offset));
                if (n <= 0) throw new IllegalStateException();
                offset += n;
            }
            if (ticket == epoch) output.stop();
        } catch (RuntimeException failure) {
            synchronized (this) {
                if (ticket == epoch) error = NativeStrings.get(context, R.string.voice_play);
            }
        } finally {
            if (output != null) output.release();
            synchronized (this) {
                if (ticket == epoch) state = "ready";
            }
        }
    }

    private void submit(int ticket, byte[] pcm, String id, String key, TargetPrefsStore.TargetDescriptor bound) {
        try {
            String pendingId = RecordingEndpoint.submitSample(pcm, id, bound.baseUrl, bound.instanceId,
                    key, () -> ticket == epoch ? token(bound) : "",
                    "local".equals(bound.mode) ? MemoBatonHostService.getRustLocalConsoleToken(context) : "");
            synchronized (this) {
                if (ticket != epoch) return;
                pending = pendingId;
                sample = null;
                Arrays.fill(pcm, (byte) 0);
                state = "submitted";
            }
        } catch (Exception failure) {
            synchronized (this) {
                if (ticket != epoch) return;
                state = "ready";
                error = NativeStrings.get(context, failure instanceof RecordingEndpoint.IntakePaused
                        ? R.string.voice_paused : failure instanceof RecordingEndpoint.InvalidSample
                        ? R.string.voice_invalid : R.string.voice_submit);
            }
        }
    }
}
