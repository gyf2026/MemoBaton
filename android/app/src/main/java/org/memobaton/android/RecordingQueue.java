package org.memobaton.android;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.HashSet;
import java.util.HashMap;
import java.util.Map;
import java.util.List;
import java.util.ArrayList;
import java.util.UUID;
import java.util.Arrays;
import java.util.Comparator;
import java.util.Set;

/**
 * Duration-bounded offline PCM queue (16kHz / 16-bit / mono = 32,000 B/s).
 * Retains up to 12 hours of unuploaded audio and rolls over by evicting the
 * oldest persisted clips FIFO when the duration cap or disk headroom is reached.
 * A .pcm becomes visible to the uploader only after its metadata and audio are
 * durably synced to disk.
 */
final class RecordingQueue {
    static final int BYTES_PER_SECOND = 16000 * 2;
    static final long MAX_DURATION_SECONDS = 12L * 3600L; // 43,200s (12 hours)
    static final long MAX_BYTES = MAX_DURATION_SECONDS * BYTES_PER_SECOND; // 1,382,400,000 B
    static final long MIN_FREE_DISK_HEADROOM_BYTES = 16L * 1024L * 1024L; // 16 MiB safety margin

    /** Kept only as a soft display reference for legacy diagnostics. */
    static final int MAX_FILES = (int) (MAX_DURATION_SECONDS / 10L); // 4,320 x 10s clips

    static boolean hasRoom(File dir, int bytes) {
        return dir != null
                && bytes >= 0
                && bytes <= MAX_BYTES
                && dir.getUsableSpace() >= (long) bytes + 65536L;
    }

    static final class Totals {
        final int count;
        final long bytes;
        final Map<String, Integer> byTarget = new HashMap<>();
        final Set<String> remoteTargets = new HashSet<>();
        final Map<List<String>, Integer> byBinding = new HashMap<>();

        int countFor(List<String> binding) {
            return byBinding.getOrDefault(binding, 0);
        }

        void include(File pcm) {
            Owner owner = owners.get(pcm);
            if (owner == null) {
                try {
                    owner = new Owner(pcm, new String(Files.readAllBytes(pairedMetaFile(pcm).toPath()), StandardCharsets.UTF_8));
                    owners.put(pcm, owner);
                } catch (IOException e) {
                    // An interrupted read must not permanently relabel the clip as another center's.
                    cachedTotals = null;
                    return;
                }
            }
            if (owner.target != null) {
                byTarget.merge(owner.target, 1, Integer::sum);
                if (owner.binding != null) {
                    byBinding.merge(owner.binding, 1, Integer::sum);
                    if (owner.remote) remoteTargets.add(owner.target);
                }
            }
        }

        Totals(int count, long bytes) {
            this.count = count;
            this.bytes = bytes;
        }
    }

    // Only compare the credential fingerprint inside the host. Never use this cache to authorize uploads.
    static List<String> binding(TargetPrefsStore.TargetDescriptor target, String credentialId) {
        if (target.id.isEmpty() || target.instanceId.isEmpty() || target.baseUrl.isEmpty()
                || credentialId.isEmpty()) return null;
        return Arrays.asList(target.id, target.instanceId, target.mode, target.runtime,
                target.baseUrl.replaceAll("/+$", ""), credentialId);
    }

    private static final Map<File, Owner> owners = new HashMap<>();

    private static final class Owner {
        // A fresh handle on publication or recovery invalidates stale confirmations, even for reused paths.
        final String handle = UUID.randomUUID().toString();
        String target;
        boolean remote;
        List<String> binding;

        Owner(File pcm, String metadata) {
            try {
                Map<String, Object> fields = TargetPrefsStore.parseJsonObject(metadata);
                TargetPrefsStore.TargetDescriptor original = new TargetPrefsStore.TargetDescriptor(
                        (String) fields.get("target_id"), (String) fields.get("target_mode"),
                        (String) fields.get("target_runtime"), (String) fields.get("target_url"),
                        (String) fields.get("target_instance_id"));
                if (!original.id.isEmpty() && !original.instanceId.isEmpty()) target = original.id;
                String credential = (String) fields.get("credential_id");
                String id = (String) fields.get("id");
                if (id != null && !id.isEmpty() && credential != null
                        && pcm.getName().equals(parseTimestampPrefix(pcm) + "-" + id + ".pcm")) {
                    remote = "remote".equals(original.mode);
                    binding = binding(original, credential);
                }
            } catch (Exception ignored) {
                // Malformed metadata counts toward occupied space but never authorizes delivery.
            }
        }
    }

    // Queue operations are serialized under this lock. A WebView timer may
    // request the same totals every second, even with 4,320 clips on disk.
    private static File cachedDir;
    private static Totals cachedTotals;

    static synchronized Totals totals(File dir) {
        if (dir == null) return new Totals(0, 0);
        if (dir.equals(cachedDir) && cachedTotals != null) return cachedTotals;
        File[] clips = dir.listFiles((d, name) -> name.endsWith(".pcm"));
        if (clips == null) return new Totals(0, 0);
        long total = 0L;
        for (File clip : clips) total += clip.length();
        if (!dir.equals(cachedDir)) owners.clear();
        cachedDir = dir;
        Totals current = new Totals(clips.length, total);
        cachedTotals = current;
        for (File clip : clips) current.include(clip);
        return current;
    }

    static long queuedBytes(File dir) {
        return totals(dir).bytes;
    }

    static long queuedDurationSeconds(File dir) {
        return queuedBytes(dir) / BYTES_PER_SECOND;
    }

    static long parseTimestampPrefix(File file) {
        String name = file.getName();
        int dash = name.indexOf('-');
        if (dash > 0) {
            try {
                return Long.parseLong(name.substring(0, dash));
            } catch (NumberFormatException ignored) {
                // Fall back to file modification timestamp.
            }
        }
        return file.lastModified();
    }

    static synchronized File[] listClipsOldestFirst(File dir) throws IOException {
        File[] clips = dir.listFiles((d, name) -> name.endsWith(".pcm"));
        if (clips == null) throw new IOException("无法读取录音队列");
        Arrays.sort(clips, Comparator
                .comparingLong(RecordingQueue::parseTimestampPrefix)
                .thenComparingLong(File::lastModified)
                .thenComparing(File::getName));
        return clips;
    }

    private static File pairedMetaFile(File pcmFile) {
        String name = pcmFile.getName();
        if (name.endsWith(".pcm")) {
            return new File(pcmFile.getParentFile(), name.substring(0, name.length() - 4) + ".json");
        }
        return new File(pcmFile.getParentFile(), name + ".json");
    }

    private static void write(File path, byte[] bytes) throws IOException {
        try (FileOutputStream stream = new FileOutputStream(path)) {
            stream.write(bytes);
            stream.getFD().sync();
        }
    }

    // Leases are acquired under the queue lock, but network I/O never holds it.
    static final Set<File> uploading = new HashSet<>();

    static synchronized int uploadingFor(List<String> binding) {
        if (binding == null) return 0;
        int count = 0;
        for (File file : uploading) {
            Owner owner = owners.get(file);
            if (owner != null && binding.equals(owner.binding)) count++;
        }
        return count;
    }

    static final class Clip {
        final String handle, target;
        final long time;
        final boolean current, busy;
        final int group;

        Clip(File file, Owner owner, List<String> active, int group) {
            handle = owner == null ? "" : owner.handle;
            target = owner == null ? null : owner.target;
            time = parseTimestampPrefix(file);
            current = active != null && owner != null && active.equals(owner.binding);
            busy = uploading.contains(file);
            this.group = group;
        }
    }

    static synchronized List<Clip> pending(File dir, List<String> active) throws IOException {
        totals(dir);
        List<Clip> result = new ArrayList<>();
        Map<List<String>, Integer> groups = new HashMap<>();
        for (File file : listClipsOldestFirst(dir)) {
            Owner owner = owners.get(file);
            int group = owner == null || owner.binding == null ? 0
                    : groups.computeIfAbsent(owner.binding, ignored -> groups.size() + 1);
            result.add(new Clip(file, owner, active, group));
        }
        return result;
    }

    static synchronized boolean discard(File dir, String handle) throws IOException {
        if (dir == null || !dir.equals(cachedDir) || handle == null || handle.isEmpty()) return false;
        for (Map.Entry<File, Owner> entry : owners.entrySet()) {
            if (!handle.equals(entry.getValue().handle)) continue;
            File file = entry.getKey();
            if (uploading.contains(file) || !file.isFile()) return false;
            cachedTotals = null;
            discardOldest(new File[] {file}, 1);
            return true;
        }
        return false;
    }

    static final class CleanupPending extends IOException {
        CleanupPending(IOException cause) {
            super("录音已保存，缓存清理未完成", cause);
        }
    }

    static int persist(File dir, String key, byte[] audio, String metadata) throws IOException {
        return persist(dir, key, audio, metadata, MAX_BYTES, MIN_FREE_DISK_HEADROOM_BYTES);
    }

    static int persist(File dir, String key, byte[] audio, String metadata, long maxBytes, long headroom)
            throws IOException {
        return append(dir, key, audio, metadata, maxBytes, headroom).count();
    }

    static synchronized Roll append(File dir, String key, byte[] audio, String metadata,
                                    long maxBytes, long headroom) throws IOException {
        if (dir == null || audio == null || audio.length > maxBytes
                || (audio.length == 0 && !Boolean.TRUE.equals(
                    TargetPrefsStore.parseJsonObject(metadata).get("recording_flush")))) {
            throw new IOException("录音片段超出缓存上限");
        }
        File pcm = new File(dir, key + ".pcm");
        File meta = pairedMetaFile(pcm);
        File pending = new File(dir, key + ".tmp");
        if (pcm.exists() || meta.exists() || pending.exists()) throw new IOException("录音编号重复");

        File[] existing = listClipsOldestFirst(dir);
        Roll roll;
        try {
            write(meta, metadata.getBytes(StandardCharsets.UTF_8));
            write(pending, audio);
            // Plan against post-write space. Never delete more to chase a moving
            // free-space reading, and never delete anything before publication.
            roll = plan(existing, maxBytes - audio.length, headroom - dir.getUsableSpace());
            Files.move(pending.toPath(), pcm.toPath(), StandardCopyOption.ATOMIC_MOVE);
            // Publication often runs on the interrupted capture thread during stop.
            // Reuse the metadata already in memory instead of reading it back from NIO.
            if (!dir.equals(cachedDir)) {
                owners.clear();
                cachedDir = dir;
            }
            owners.put(pcm, new Owner(pcm, metadata));
            cachedTotals = null;
        } catch (IOException e) {
            pending.delete();
            meta.delete();
            throw e;
        }

        try {
            discardFiles(roll.evict);
            if (dir.getUsableSpace() < headroom) throw new IOException("存储空间不足");
        } catch (IOException e) {
            // The new pair is committed. A restart can finish the duration trim.
            throw new CleanupPending(e);
        }
        return roll;
    }

    static final class Roll {
        final int duration;
        final int space;
        final File[] evict;

        Roll(int duration, int space) {
            this(duration, space, new File[0]);
        }

        Roll(int duration, int space, File[] evict) {
            this.duration = duration;
            this.space = space;
            this.evict = evict;
        }

        int count() { return duration + space; }
    }

    private static Roll plan(File[] existing, long limit, long shortage) throws IOException {
        long excess = -limit;
        for (File file : existing) excess += file.length();
        java.util.List<File> victims = new java.util.ArrayList<>();
        int duration = 0;
        for (File candidate : existing) {
            if (excess <= 0 && shortage <= 0) break;
            if (uploading.contains(candidate)) continue;
            if (!candidate.isFile()) throw new IOException("录音文件异常");
            victims.add(candidate);
            if (excess > 0) duration++;
            long bytes = candidate.length();
            excess -= bytes;
            shortage -= bytes;
        }
        if (excess > 0 || shortage > 0) {
            throw new IOException("存储空间不足，无法保存新录音");
        }
        return new Roll(duration, victims.size() - duration, victims.toArray(new File[0]));
    }

    private static void discardFiles(File[] files) throws IOException {
        discardOldest(files, files.length);
    }

    private static void discardOldest(File[] files, int count) throws IOException {
        for (int i = 0; i < count; i++) {
            Files.delete(files[i].toPath());
            owners.remove(files[i]);
            Files.deleteIfExists(pairedMetaFile(files[i]).toPath());
        }
    }

    static synchronized int recover(File dir, long maxBytes) throws IOException {
        cachedTotals = null;
        owners.clear();
        // A .tmp without atomic publication may be a partial PCM. Never promote it.
        File[] remnants = dir.listFiles((d, n) -> n.endsWith(".tmp") || n.endsWith(".json"));
        if (remnants == null) throw new IOException("无法读取录音队列");
        for (File file : remnants) {
            String name = file.getName();
            if (!file.isFile()) continue;
            if (name.endsWith(".tmp") || !new File(dir, name.substring(0, name.length() - 5) + ".pcm").exists()) {
                Files.deleteIfExists(file.toPath());
            }
        }
        File[] files = listClipsOldestFirst(dir);
        Roll roll = plan(files, maxBytes, 0);
        discardFiles(roll.evict);
        return roll.count();
    }

    interface Upload {
        void send(byte[] audio) throws Exception;
    }

    static void deliver(File pcm, File meta, Upload upload) throws Exception {
        synchronized (RecordingQueue.class) {
            if (!pcm.isFile() || !meta.isFile() || !uploading.add(pcm)) {
                throw new IOException("录音不可用或正在上传");
            }
        }
        try {
            upload.send(Files.readAllBytes(pcm.toPath()));
            synchronized (RecordingQueue.class) {
                Files.delete(pcm.toPath());
                owners.remove(pcm);
                cachedTotals = null;
                Files.deleteIfExists(meta.toPath());
            }
        } finally {
            synchronized (RecordingQueue.class) {
                uploading.remove(pcm);
            }
        }
    }
}
