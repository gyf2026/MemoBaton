package org.memobaton.android;

import java.io.File;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import static org.junit.Assert.*;

public class RecordingQueueTest {
    @Rule public TemporaryFolder tmp = new TemporaryFolder();

    private static String metadata(String id, String instance, String grant) {
        return "{\"target_id\":\"remote\",\"target_instance_id\":\"" + instance
                + "\",\"target_mode\":\"remote\",\"target_runtime\":\"remote\",\"target_url\":\"https://example.test\","
                + "\"id\":\"" + id + "\",\"credential_id\":\"" + grant + "\"}";
    }

    private static java.util.List<String> binding(String instance, String grant) {
        return RecordingQueue.binding(new TargetPrefsStore.TargetDescriptor(
                "remote", "remote", "remote", "https://example.test/", instance), grant);
    }

    @Test public void queueDisplayCountsOnlyOriginalBinding() throws Exception {
        File dir = tmp.getRoot();
        RecordingQueue.persist(dir, "1-a", new byte[2], metadata("a", "first", "old"));
        assertEquals(1, RecordingQueue.totals(dir).count);
        assertEquals(0, RecordingQueue.totals(dir).countFor(binding("first", "new")));
        RecordingQueue.persist(dir, "2-b", new byte[2], metadata("b", "first", "new"));
        RecordingQueue.persist(dir, "3-c", new byte[2], "invalid");
        RecordingQueue.Totals totals = RecordingQueue.totals(dir);
        assertEquals(3, totals.count);
        assertEquals(Integer.valueOf(2), totals.byTarget.get("remote"));
        assertEquals(1, totals.countFor(binding("first", "new")));
        assertEquals(0, totals.countFor(binding("replaced", "new")));
        assertEquals(0, totals.countFor(null));
        java.util.List<RecordingQueue.Clip> clips = RecordingQueue.pending(dir, binding("first", "new"));
        assertFalse(clips.get(0).current);
        assertTrue(clips.get(1).current);
        assertNotEquals(clips.get(0).group, clips.get(1).group);
        assertEquals(0, clips.get(2).group);
        assertFalse(RecordingQueue.discard(dir, "../1-a.pcm"));
        String handle = clips.get(0).handle;
        assertTrue(RecordingQueue.discard(dir, handle));
        assertFalse(new File(dir, "1-a.json").exists());
        assertEquals(2, RecordingQueue.totals(dir).count);
        assertTrue(new File(dir, "2-b.pcm").exists());
        RecordingQueue.persist(dir, "1-a", new byte[2], metadata("a", "first", "new"));
        assertFalse(RecordingQueue.discard(dir, handle));
        assertEquals(3, RecordingQueue.totals(dir).count);
    }

    @Test public void recoveryInvalidatesSelectionWithoutChangingOriginalBinding() throws Exception {
        File dir = tmp.getRoot();
        RecordingQueue.persist(dir, "1-a", new byte[2], metadata("a", "first", "old"));
        java.util.List<String> active = binding("first", "old");
        String handle = RecordingQueue.pending(dir, active).get(0).handle;
        RecordingQueue.recover(dir, RecordingQueue.MAX_BYTES);
        assertEquals(1, RecordingQueue.totals(dir).countFor(active));
        assertFalse(RecordingQueue.discard(dir, handle));
        assertTrue(RecordingQueue.pending(dir, active).get(0).current);
    }

    @Test public void stopPublishesOwnerEvenWhenCaptureThreadIsInterrupted() throws Exception {
        File dir = tmp.getRoot();
        String json = metadata("a", "first", "old");
        java.util.List<String> active = binding("first", "old");
        RecordingQueue.persist(dir, "1-a", new byte[8], json);
        Thread.currentThread().interrupt();
        try {
            assertEquals(1, RecordingQueue.totals(dir).countFor(active));
        } finally {
            Thread.interrupted();
        }
        String handle = RecordingQueue.pending(dir, active).get(0).handle;
        RecordingQueue.deliver(new File(dir, "1-a.pcm"), new File(dir, "1-a.json"), data -> {
            assertEquals(1, RecordingQueue.uploadingFor(active));
            assertEquals(0, RecordingQueue.uploadingFor(binding("first", "new")));
            assertTrue(RecordingQueue.pending(dir, active).get(0).busy);
            assertFalse(RecordingQueue.discard(dir, handle));
        });
        assertEquals(0, RecordingQueue.uploadingFor(active));
        assertFalse(RecordingQueue.discard(dir, handle));
    }

    @Test public void cutAtNearbyPauseAndKeepSubsecondTail() {
        byte[] pcm = new byte[ContinuousRecorder.CHUNK_BYTES];
        assertEquals(pcm.length, ContinuousRecorder.pauseBoundary(pcm));
        java.util.Arrays.fill(pcm, (byte)7);
        assertEquals(pcm.length, ContinuousRecorder.pauseBoundary(pcm));
        java.util.Arrays.fill(pcm, 9500 * 32, 9700 * 32, (byte)0);
        int cut = ContinuousRecorder.pauseBoundary(pcm);
        assertEquals(9600 * 32, cut);
        assertTrue(pcm.length - cut >= ContinuousRecorder.MIN_FLUSH_BYTES);
    }

    @Test public void silenceDetectionUsesOnlyTheCurrentRead() {
        byte[] samples = {0, 0, 1, 0};
        assertTrue(ContinuousRecorder.allZero(samples, 2));
        assertFalse(ContinuousRecorder.allZero(samples, 4));
        assertTrue(ContinuousRecorder.allZero(new byte[96000], 96000));
    }

    @Test public void totalsFollowPublicationAndSuccessfulDeliveryOnly() throws Exception {
        File dir = tmp.getRoot();
        assertEquals(0, RecordingQueue.totals(dir).count);
        RecordingQueue.persist(dir, "1-test", new byte[6], "meta");
        RecordingQueue.Totals cached = RecordingQueue.totals(dir);
        assertEquals(1, cached.count);
        assertEquals(6L, cached.bytes);
        assertSame(cached, RecordingQueue.totals(dir));
        File pcm = new File(dir, "1-test.pcm");
        File meta = new File(dir, "1-test.json");
        assertThrows(IOException.class, () -> RecordingQueue.deliver(pcm, meta, bytes -> {
            throw new IOException("offline");
        }));
        assertEquals(6L, RecordingQueue.totals(dir).bytes);
        RecordingQueue.deliver(pcm, meta, bytes -> {});
        assertEquals(0, RecordingQueue.totals(dir).count);
        assertEquals(0L, RecordingQueue.totals(dir).bytes);
    }

    @Test public void retryPolicyStopsOnRevocationOrMismatchedInstance() {
        for (int status : new int[]{401, 403, 409, 307}) assertFalse(RecordingRetryJob.shouldRetry(status));
        for (int status : new int[]{408, 429, 500, 503}) assertTrue(RecordingRetryJob.shouldRetry(status));
    }

    @Test public void retainsAudioAndTargetUntilReceipt() throws Exception {
        File dir = tmp.getRoot();
        byte[] sample = {1, 2, 3, 4};
        RecordingQueue.persist(dir, "1-test", sample, "remote-A");
        File pcm = new File(dir, "1-test.pcm");
        File meta = new File(dir, "1-test.json");
        assertThrows(IOException.class, () -> RecordingQueue.deliver(pcm, meta, data -> {
            throw new IOException("offline");
        }));
        assertArrayEquals(sample, Files.readAllBytes(pcm.toPath()));
        assertEquals("remote-A", new String(Files.readAllBytes(meta.toPath()), StandardCharsets.UTF_8));
        RecordingQueue.deliver(pcm, meta, data -> assertArrayEquals(sample, data));
        assertFalse(pcm.exists());
        assertFalse(meta.exists());
    }

    @Test public void evictsOldestClipsFifoWhenExceedingDurationCap() throws Exception {
        File dir = tmp.getRoot();
        int oneSecBytes = RecordingQueue.BYTES_PER_SECOND;
        long threeSecCap = 3L * oneSecBytes;

        assertEquals(0, RecordingQueue.persist(dir, "1000-c1", new byte[oneSecBytes], "m1", threeSecCap, 0L));
        assertEquals(0, RecordingQueue.persist(dir, "2000-c2", new byte[oneSecBytes], "m2", threeSecCap, 0L));
        assertEquals(0, RecordingQueue.persist(dir, "3000-c3", new byte[oneSecBytes], "m3", threeSecCap, 0L));
        assertEquals(3L, RecordingQueue.queuedDurationSeconds(dir));

        // 4th 1-second clip must evict 1000-c1 (.pcm + .json) and retain c2, c3, c4.
        assertEquals(1, RecordingQueue.persist(dir, "4000-c4", new byte[oneSecBytes], "m4", threeSecCap, 0L));
        assertFalse(new File(dir, "1000-c1.pcm").exists());
        assertFalse(new File(dir, "1000-c1.json").exists());
        assertTrue(new File(dir, "2000-c2.pcm").exists());
        assertTrue(new File(dir, "3000-c3.pcm").exists());
        assertTrue(new File(dir, "4000-c4.pcm").exists());
        assertEquals(3L, RecordingQueue.queuedDurationSeconds(dir));

        // A 2-second clip must evict both 2000-c2 and 3000-c3 to stay within 3 seconds.
        assertEquals(2, RecordingQueue.persist(dir, "5000-c5", new byte[2 * oneSecBytes], "m5", threeSecCap, 0L));
        assertFalse(new File(dir, "2000-c2.pcm").exists());
        assertFalse(new File(dir, "3000-c3.pcm").exists());
        assertTrue(new File(dir, "4000-c4.pcm").exists());
        assertTrue(new File(dir, "5000-c5.pcm").exists());
        assertEquals(3L, RecordingQueue.queuedDurationSeconds(dir));
    }

    @Test public void sortsByNumericTimestampPrefixAcrossDigitBoundaries() throws Exception {
        File dir = tmp.getRoot();
        long cap = 10L;
        assertEquals(0, RecordingQueue.persist(dir, "999-early", new byte[5], "early", cap, 0L));
        assertEquals(0, RecordingQueue.persist(dir, "1000-later", new byte[5], "later", cap, 0L));
        // Lexicographically "1000-later" < "999-early", numerically 999 < 1000 -> must evict 999-early!
        assertEquals(1, RecordingQueue.persist(dir, "1001-newest", new byte[5], "newest", cap, 0L));
        assertFalse(new File(dir, "999-early.pcm").exists());
        assertFalse(new File(dir, "999-early.json").exists());
        assertTrue(new File(dir, "1000-later.pcm").exists());
        assertTrue(new File(dir, "1001-newest.pcm").exists());
    }

    @Test public void writeFailureDoesNotPublishPartialClipOrEvictExistingClips() throws Exception {
        File dir = tmp.getRoot();
        long cap = 10L;
        assertEquals(0, RecordingQueue.persist(dir, "100-keep", new byte[10], "keep", cap, 0L));
        tmp.newFolder("200-fail.tmp");
        assertThrows(IOException.class, () -> RecordingQueue.persist(dir, "200-fail", new byte[6], "fail", cap, 0L));
        assertFalse(new File(dir, "200-fail.pcm").exists());
        assertFalse(new File(dir, "200-fail.json").exists());
        assertTrue(new File(dir, "100-keep.pcm").exists());
        assertTrue(new File(dir, "100-keep.json").exists());
    }

    @Test public void impossibleHeadroomKeepsBothOldPairs() throws Exception {
        File dir = new File(tmp.getRoot().getPath()) {
            @Override public long getUsableSpace() { return 12L * 1024 * 1024; }
        };
        byte[] second = new byte[RecordingQueue.BYTES_PER_SECOND];
        for (int i = 1; i <= 2; i++) {
            RecordingQueue.persist(dir, i + "-old", second, "meta", RecordingQueue.MAX_BYTES, 0);
        }
        assertThrows(IOException.class, () -> RecordingQueue.persist(dir, "3-new", second, "new"));
        assertEquals(4, dir.list().length);
        for (int i = 1; i <= 2; i++) {
            assertArrayEquals(second, Files.readAllBytes(new File(dir, i + "-old.pcm").toPath()));
            assertTrue(new File(dir, i + "-old.json").exists());
        }
    }

    @Test public void twelveHourBoundaryUsesActualDurationAndOnlyNecessaryEviction() throws Exception {
        File dir = tmp.getRoot();
        byte[] second = new byte[RecordingQueue.BYTES_PER_SECOND];
        RecordingQueue.persist(dir, "1-old", second, "a");
        // Sparse filler keeps this test independent of real device space and speed.
        try (java.io.RandomAccessFile filler = new java.io.RandomAccessFile(new File(dir, "2-fill.pcm"), "rw")) {
            filler.setLength(RecordingQueue.MAX_BYTES - 2L * second.length);
        }
        Files.write(new File(dir, "2-fill.json").toPath(), new byte[]{1});
        assertEquals(43199, RecordingQueue.queuedDurationSeconds(dir));
        assertEquals(0, RecordingQueue.persist(dir, "3-at", second, "c"));
        assertEquals(43200, RecordingQueue.queuedDurationSeconds(dir));
        assertEquals(1, RecordingQueue.persist(dir, "4-over", second, "d"));
        assertEquals(43200, RecordingQueue.queuedDurationSeconds(dir));
        assertFalse(new File(dir, "1-old.pcm").exists());
        assertTrue(new File(dir, "4-over.pcm").exists());
    }

    @Test public void diskRollReclaimsOnlyNecessaryClips() throws Exception {
        File dir = new File(tmp.getRoot().getPath()) {
            @Override public long getUsableSpace() { return new File(this, "1-old.pcm").exists() ? 8 : 10; }
        };
        RecordingQueue.persist(dir, "1-old", new byte[2], "a", 20, 0);
        RecordingQueue.persist(dir, "2-old", new byte[2], "b", 20, 0);
        RecordingQueue.Roll roll = RecordingQueue.append(dir, "3-new", new byte[2], "c", 20, 10);
        assertEquals(1, roll.space);
        assertEquals(0, roll.duration);
        assertFalse(new File(dir, "1-old.pcm").exists());
        assertTrue(new File(dir, "2-old.pcm").exists());
    }

    @Test public void rollingEvictionSkipsUploadingOldestClip() throws Exception {
        File dir = tmp.getRoot();
        long cap = 10L;
        RecordingQueue.persist(dir, "100-inflight", new byte[5], "a", cap, 0L);
        RecordingQueue.persist(dir, "200-evictable", new byte[5], "b", cap, 0L);
        File inflight = new File(dir, "100-inflight.pcm");
        RecordingQueue.uploading.add(inflight);
        try {
            RecordingQueue.Roll roll = RecordingQueue.append(dir, "300-new", new byte[5], "c", cap, 0L);
            assertEquals(1, roll.duration);
            assertTrue(inflight.exists());
            assertFalse(new File(dir, "200-evictable.pcm").exists());
            assertTrue(new File(dir, "300-new.pcm").exists());
        } finally {
            RecordingQueue.uploading.remove(inflight);
        }
    }

    @Test public void recoveryAfterPublicationAndPartialDeletionIsIdempotent() throws Exception {
        File dir = tmp.getRoot();
        RecordingQueue.persist(dir, "1-old", new byte[2], "a");
        RecordingQueue.persist(dir, "2-new", new byte[2], "b");
        tmp.newFile("0-deleted.json");
        tmp.newFile("3-staged.json");
        tmp.newFile("3-staged.tmp");
        assertEquals(1, RecordingQueue.recover(dir, 2));
        assertEquals(0, RecordingQueue.recover(dir, 2));
        assertEquals(2, dir.list().length);
        assertTrue(new File(dir, "2-new.pcm").isFile());
        assertTrue(new File(dir, "2-new.json").isFile());
    }

    @Test public void inflightClipProtectedUntilReceiptWithoutHoldingQueueLock() throws Exception {
        File dir = tmp.getRoot();
        RecordingQueue.persist(dir, "1-old", new byte[2], "a", 2, 0);
        File pcm = new File(dir, "1-old.pcm");
        File meta = new File(dir, "1-old.json");
        RecordingQueue.deliver(pcm, meta, data -> {
            java.util.concurrent.FutureTask<Void> concurrent = new java.util.concurrent.FutureTask<>(() -> {
                assertThrows(IOException.class, () -> RecordingQueue.persist(dir, "2-new", new byte[2], "b", 2, 0));
                assertTrue(pcm.exists() && meta.exists());
                return null;
            });
            new Thread(concurrent).start();
            concurrent.get(2, java.util.concurrent.TimeUnit.SECONDS);
        });
        assertEquals(0, RecordingQueue.persist(dir, "2-new", new byte[2], "b", 2, 0));
    }

    @Test public void publicationFailurePreservesCompleteOldPair() throws Exception {
        RecordingQueue.persist(tmp.getRoot(), "1-old", new byte[4], "old", 4, 0);
        File dir = new File(tmp.getRoot().getPath()) {
            @Override public long getUsableSpace() {
                // Simulate a failed final rename after successful temp writes.
                assertTrue(new File(this, "2-new.pcm").mkdir());
                return 100;
            }
        };
        assertThrows(IOException.class, () ->
                RecordingQueue.persist(dir, "2-new", new byte[4], "new", 4, 0));
        assertTrue(new File(dir, "1-old.pcm").isFile());
        assertTrue(new File(dir, "1-old.json").isFile());
        assertFalse(new File(dir, "2-new.json").exists());
        assertFalse(new File(dir, "2-new.tmp").exists());
    }

    @Test public void cleanupFailurePreservesPublishedPairAndCanResume() throws Exception {
        File dir = tmp.getRoot();
        RecordingQueue.persist(dir, "1-old", new byte[2], "a", 4, 0);
        RecordingQueue.persist(dir, "2-old", new byte[2], "b", 4, 0);
        // Fail deletion of the first sidecar after its PCM is removed.
        File sidecar = new File(dir, "1-old.json");
        assertTrue(sidecar.delete());
        assertTrue(sidecar.mkdir());
        File obstruction = new File(sidecar, "busy");
        assertTrue(obstruction.createNewFile());
        assertThrows(RecordingQueue.CleanupPending.class, () ->
                RecordingQueue.persist(dir, "3-new", new byte[4], "c", 4, 0));
        assertTrue(new File(dir, "3-new.pcm").isFile());
        assertTrue(new File(dir, "3-new.json").isFile());
        assertTrue(obstruction.delete());
        assertTrue(sidecar.delete());
        assertEquals(1, RecordingQueue.recover(dir, 4));
        assertEquals(2, dir.list().length);
        assertTrue(new File(dir, "3-new.pcm").isFile());
    }
}
