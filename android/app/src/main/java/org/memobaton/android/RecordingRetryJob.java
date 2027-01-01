package org.memobaton.android;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;

import java.io.File;
import java.io.IOException;
import java.util.HashSet;
import java.util.Set;
import java.util.function.BooleanSupplier;
import java.util.function.Function;
import java.util.function.IntPredicate;
import java.util.function.LongSupplier;
import java.util.function.Supplier;

import org.memobaton.android.TargetPrefsStore.TargetDescriptor;

/** Finish pending remote clips after recording ends, without starting Core or a microphone service. */
public final class RecordingRetryJob extends JobService {
    // Eight normal clips cover about 80s of capture. On slower links stop starting
    // new clips after 20s, leaving room for an in-flight probe/status/POST. This
    // is a soft budget, independent of the device's JobScheduler timeout.
    static final int MAX_CLIPS = 8;
    static final long BUDGET_MS = 20_000L;
    static final long CONTINUE_MS = 5_000L;
    private static volatile JobParameters running;
    private static final Slots slots = new Slots();
    private static volatile long requests;

    // jobFinished is asynchronous. Hand off to the other ID BEFORE reporting
    // success, so neither an old pending entry nor process death loses the wakeup.
    // All production access is serialized on RecordingRetryJob.class.
    static final class Slots {
        static final int FIRST = 4102, SECOND = 4104;
        int retiring;

        boolean enqueue(int current, IntPredicate pending, IntPredicate submit) {
            // Only an external request can join the active/pending round. During
            // handoff an old entry in the other slot may still be retiring.
            if (current == 0 && ((retiring != FIRST && pending.test(FIRST))
                    || (retiring != SECOND && pending.test(SECOND)))) return true;
            int skip = current != 0 ? current : retiring;
            int next = skip == FIRST ? SECOND : FIRST;
            if (current != 0 && next != retiring && pending.test(next)) return true;
            return submit.test(next);
        }
    }

    private static volatile String manualTarget = "";
    private static volatile String result = "";
    private static volatile boolean busy;

    private static volatile long finishedAt;
    private static volatile RecordingQueue.Totals blockedQueue;

    static boolean needsOriginalGrant(RecordingQueue.Totals totals) {
        return blockedQueue == totals;
    }

    static void clearProgress() {
        manualTarget = "";
    }

    static String progress(String targetId, String instanceId) {
        if (!busy && android.os.SystemClock.elapsedRealtime() - finishedAt > 15000) return "";
        return manualTarget.equals(targetId + "\n" + instanceId) ? result : "";
    }

    // A queued JobScheduler job may be in exponential backoff even when connectivity has
    // returned. A user retry runs immediately and shares the same upload lease and auth checks.
    static synchronized boolean retryNow(Context context) {
        if (busy) return true;
        Context app = context.getApplicationContext();
        TargetPrefsStore.TargetDescriptor target = TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(app));
        if (target == null || !"remote".equals(target.mode)) return false;
        manualTarget = target.id + "\n" + target.instanceId;
        result = NativeStrings.get(app, R.string.retry_active);
        busy = true;
        new Thread(() -> {
            try {
                int sent = drain(ContinuousRecorder.queueDir(app.getFilesDir()), target,
                        () -> true, id -> TargetPrefsStore.findActiveTarget(TargetPrefsStore.load(app)),
                        SecureTokenStore.get(app)::getRemote, null);
                result = sent > 0 ? NativeStrings.get(app, R.string.retry_done, sent) : NativeStrings.get(app, R.string.retry_pair);
            } catch (ContinuousRecorder.HttpStatusException http) {
                result = shouldRetry(http.statusCode) ? NativeStrings.get(app, R.string.retry_later) : NativeStrings.get(app, R.string.retry_denied);
                if (shouldRetry(http.statusCode)) schedule(app);
            } catch (Exception failure) {
                result = NativeStrings.get(app, R.string.retry_failed);
                schedule(app);
            } finally {
                finishedAt = android.os.SystemClock.elapsedRealtime();
                busy = false;
            }
        }, "memobaton-retry-now").start();
        return true;
    }

    static synchronized boolean schedule(Context context) {
        if (RecordingQueue.totals(ContinuousRecorder.queueDir(context.getFilesDir())).remoteTargets.isEmpty()) {
            return false;
        }
        if (running != null) {
            requests++;
            return true;
        }
        return enqueue(context, 0, 0);
    }

    private static boolean enqueue(Context context, int current, long delay) {
        try {
            JobScheduler scheduler = context.getSystemService(JobScheduler.class);
            if (scheduler == null) return false;
            return slots.enqueue(current, id -> scheduler.getPendingJob(id) != null, id -> {
                JobInfo.Builder job = new JobInfo.Builder(id, new ComponentName(context, RecordingRetryJob.class))
                        .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                        .setBackoffCriteria(30000L, JobInfo.BACKOFF_POLICY_EXPONENTIAL);
                if (delay > 0) job.setMinimumLatency(delay);
                return scheduler.schedule(job.build()) == JobScheduler.RESULT_SUCCESS;
            });
        } catch (RuntimeException rejected) {
            // A scheduler rejection must not interrupt recorder or service teardown.
            return false;
        }
    }

    @Override public boolean onStartJob(JobParameters params) {
        final long request;
        synchronized (RecordingRetryJob.class) {
            if (running != null) return false;
            running = params;
            request = requests;
        }
        new Thread(() -> {
            File dir = ContinuousRecorder.queueDir(getFilesDir());
            Batch batch = new Batch(android.os.SystemClock::elapsedRealtime);
            Function<String, TargetDescriptor> saved = id -> TargetPrefsStore.findTarget(TargetPrefsStore.load(this), id);
            Function<TargetDescriptor, String> token = t -> SecureTokenStore.get(this).getRemote(t);
            boolean retry;
            try {
                retry = retrySaved(dir, () -> running == params, saved, token, batch);
            } catch (Exception failure) {
                retry = true;
            }
            // Resolve credentials outside the lifecycle lock. A concurrent schedule()
            // can publish a tail even after the worker enumerated the last file.
            while (running == params) {
                long observed = requests;
                RecordingQueue.Totals remaining = RecordingQueue.totals(dir);
                boolean follow = false;
                try {
                    follow = !retry && batch.shouldContinue(remaining, request != observed, saved, token);
                } catch (RuntimeException failure) {
                    retry = true;
                }
                synchronized (RecordingRetryJob.class) {
                    if (running != params) return;
                    if (!retry && !follow && observed != requests) continue;
                    if (follow) {
                        // Only confirmed progress earns a short continuation. A new
                        // external request with no progress uses normal scheduling.
                        retry = !enqueue(this, params.getJobId(), batch.sent > 0 ? CONTINUE_MS : 0);
                    }
                    blockedQueue = !retry && !follow && !remaining.remoteTargets.isEmpty() ? remaining : null;
                    slots.retiring = retry ? 0 : params.getJobId();
                    running = null;
                    jobFinished(params, retry);
                    return;
                }
            }
        }, "memobaton-retry").start();
        return true;
    }

    private static final class Yield extends Exception {}

    static final class Batch {
        final LongSupplier clock;
        final long start;
        final Set<String> denied = new HashSet<>();
        RecordingQueue.Totals initial;
        int sent;
        boolean yielded;

        Batch(LongSupplier clock) {
            this.clock = clock;
            start = clock.getAsLong();
        }

        void beforeClip() throws Yield {
            if (sent > 0 && (sent >= MAX_CLIPS || clock.getAsLong() - start >= BUDGET_MS)) {
                yielded = true;
                throw new Yield();
            }
        }

        boolean shouldContinue(RecordingQueue.Totals remaining, boolean requested,
                               Function<String, TargetDescriptor> saved, Function<TargetDescriptor, String> token) {
            // No work from a duplicate resume/stop notification. A genuinely new
            // tail replaces the cached totals, even if this round had no matches.
            if (!yielded && !(requested && remaining != initial)) return false;
            for (String id : remaining.remoteTargets) {
                if (denied.contains(id)) continue;
                TargetDescriptor target = saved.apply(id);
                if (target == null || !id.equals(target.id) || !"remote".equals(target.mode)
                        || !MainActivity.isAllowedPairingOrProbeTargetUrl(target.baseUrl)) continue;
                if (remaining.countFor(RecordingQueue.binding(target,
                        SecureTokenStore.credentialId(token.apply(target)))) > 0) return true;
            }
            return false;
        }
    }

    static boolean shouldRetry(int status) {
        return status == 408 || status == 429 || status >= 500;
    }

    // Queue metadata only nominates IDs. Resolve each from saved settings, including
    // during live authorization checks. A failed hub must not starve the others.
    static boolean retrySaved(File dir, BooleanSupplier valid, Function<String, TargetDescriptor> saved,
                              Function<TargetDescriptor, String> token, Batch batch) {
        boolean retry = false;
        batch.initial = RecordingQueue.totals(dir);
        for (String id : batch.initial.remoteTargets) {
            if (!valid.getAsBoolean()) break;
            try {
                TargetDescriptor target = saved.apply(id);
                if (target != null && id.equals(target.id)) drain(dir, target, valid, saved, token, batch);
            } catch (Yield done) {
                break;
            } catch (ContinuousRecorder.HttpStatusException http) {
                if (shouldRetry(http.statusCode)) retry = true;
                else batch.denied.add(id);
            } catch (Exception failure) {
                retry = true;
            }
        }
        return retry;
    }

    private static int drain(File dir, TargetDescriptor active, BooleanSupplier valid,
                             Function<String, TargetDescriptor> resolve,
                             Function<TargetDescriptor, String> token, Batch batch) throws Exception {
        if (active == null || !"remote".equals(active.mode)
                || !MainActivity.isAllowedPairingOrProbeTargetUrl(active.baseUrl)) return 0;
        String key = SecureTokenStore.credentialId(token.apply(active));
        return ContinuousRecorder.drainQueueInDir(dir,
                active.mode, active.baseUrl, active.runtime, active.instanceId, active.id, key,
                (pcm, meta, id, at, targetId, mode, runtime, url, instance, flush) -> {
                    if (batch != null) batch.beforeClip();
                    BooleanSupplier stillActive = () -> {
                        TargetDescriptor current = resolve.apply(targetId);
                        return valid.getAsBoolean() && current != null && targetId.equals(current.id)
                                && ContinuousRecorder.matchesQueuedTarget(mode, url, runtime, instance,
                                current.mode, current.baseUrl, current.runtime, current.instanceId);
                    };
                    RecordingQueue.deliver(pcm, meta, bytes -> uploadIfActive(flush, bytes, id, at, url,
                            instance, key, stillActive, () -> token.apply(active)));
                    if (batch != null) batch.sent++;
                });
    }

    // A queued job can outlive a saved pairing, including during the anonymous
    // instance probe or while the keystore is resolving the original credential.
    static void uploadIfActive(boolean flush, byte[] bytes, String id, long at, String url, String instance,
                               String key, BooleanSupplier stillActive, Supplier<String> token) throws IOException {
        if (!stillActive.getAsBoolean()) throw new IOException("补传已暂停");
        RecordingEndpoint.upload(flush, bytes, id, at, url, instance, key, () -> {
            String original = token.get();
            return stillActive.getAsBoolean() ? original : "";
        });
    }

    @Override public boolean onStopJob(JobParameters params) {
        synchronized (RecordingRetryJob.class) {
            if (running == null || running.getJobId() != params.getJobId()) return false;
            running = null;
            return true;
        }
    }
}
