import { ApiError } from "../sdk/index.ts";
import { ui } from "../../../shared/src/ui.ts";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Icon } from "../../../shared/ui/Visual";
import { savedHubName } from "../../../shared/ui/session";
import { localHubLabel } from "../session";
import { PendingList } from "../../../shared/ui/PendingVoiceprints";
import { Modal } from "../../../shared/ui/Modal";
import { useAction, useRead, useStoredSnapshot } from "../../../shared/ui/hooks";
import type { PendingRecording, SampleAction, SampleState } from "../bridge/nativeBridge";
import { formatDuration, pairingSuffix, targetStatusLabel } from "../components/statusHelpers";
import { RecorderIndicator, states } from "./RecorderIndicator";
import { VoiceStatus } from "./VoiceStatus";
import type { VoiceProps } from "./index";
import type { MobileAppController, MobileAppSnapshot } from "../state/appController";

export type NativeProps = VoiceProps & { controller: MobileAppController; snapshot: MobileAppSnapshot };

export function hasRecorder(p: VoiceProps): p is NativeProps {
  return (
    !!p.controller &&
    p.snapshot?.bridgeKind === "android_webview" &&
    (!!p.canRecord || p.snapshot.recorder.status !== "idle")
  );
}

const commands = {
  idle: ui("立即录音", "Record now"),
  recording: ui("停止录音", "Stop recording"),
  paused: ui("停止录音", "Stop recording"),
  interrupted: ui("停止录音", "Stop recording"),
};

// A prompt can outlive the page, a floating control or a previous identity.
function useMicIntent({ controller, snapshot }: NativeProps) {
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return async () => {
    const path = location.href;
    const position = history.state?.position;
    const mic = snapshot.micPermission === "granted" ? "granted" : await controller.requestMicPermission();
    const now = controller.getSnapshot();
    if (
      !mounted.current ||
      path !== location.href ||
      history.state?.position !== position ||
      document.hidden ||
      now.identityScopeKey !== snapshot.identityScopeKey ||
      now.switchingTargetId ||
      now.recorder.status !== snapshot.recorder.status
    )
      return ui("页面或录音目标已变化，未开始采集。", "Page or destination changed. Recording did not start.");
    if (mic !== "granted") return ui("麦克风未获授权，请在系统设置中允许录音。", "Allow microphone access in system settings.");
  };
}

function useCapture(props: NativeProps) {
  const { controller, snapshot, canRecord } = props;
  const request = useMicIntent(props);
  const { recorder, switchingTargetId, identityScopeKey } = snapshot;
  const action = useAction();
  const change = () =>
    action.run(async () => {
      if (recorder.status !== "idle") {
        await controller.stopRecording();
      } else {
        if (!canRecord || switchingTargetId) return ui("请检查当前中心与录音权限。", "Check the current hub and recording permission.");
        const warning = await request();
        if (warning) return warning;
        await controller.startRecording();
        rememberFirst(props.s.preferenceKey);
      }
      // Android queues service actions. The immediate return can still describe the old state.
      for (let i = 0; i < 4; i++) {
        const current = controller.getSnapshot();
        if (current.identityScopeKey !== identityScopeKey || current.recorder.status !== recorder.status)
          return;
        await new Promise((resolve) => window.setTimeout(resolve, 250));
        await controller.refreshDeviceState();
      }
      const current = controller.getSnapshot();
      if (current.identityScopeKey === identityScopeKey && current.recorder.status === recorder.status)
        return current.recorder.lastError || ui("录音状态尚未变化，请检查手机录音权限与中心连接。", "Recording unchanged. Check microphone access and hub connection.");
    });
  return { ...action, change };
}

export function Capture(props: NativeProps) {
  const { controller, snapshot, s, canRecord } = props;
  const { activeTarget, recorder, localHostStarting, switchingTargetId } = snapshot;
  const { status, queuedClips, elapsedSeconds, lastError } = recorder;
  const running = status === "recording";
  const changed = status !== "idle" && !!recorder.boundTargetId && recorder.boundTargetId !== activeTarget.id;
  const bound = changed ? snapshot.targets.find((t) => t.id === recorder.boundTargetId) : activeTarget;
  const local = bound?.mode === "local";
  const queued = recorder.queuedDurationSeconds ?? Math.floor(recorder.queuedBytes / 32000);
  const currentQueue = recorder.queuedForCurrent ?? queuedClips;
  const action = useCapture(props);
  const uploading = recorder.uploading || 0;
  const down = changed || activeTarget.status !== "online";
  const disabled =
    action.busy || localHostStarting || !!switchingTargetId || (!running && (!canRecord || changed));
  return (
    <div className="capture">
      <div className={"recTarget" + (down ? " down" : "")}>
        <Icon name={local ? "monitor-smartphone" : "server"} />
        {!local && ui("本机采集，上传至 ", "Recorded here, sent to ")}
        {!changed ? s.label : savedHubName(bound?.instanceId) || (local ? localHubLabel : bound?.label || ui("原记忆中心", "Original hub"))}{bound && pairingSuffix(snapshot.targets, bound.id)}
        <small>
          {changed
            ? ui("请切回原中心", "Switch to original hub")
            : uploading
              ? ui("正在上传", "Uploading")
              : currentQueue
                ? ui("有缓存", "Cached")
                : targetStatusLabel(activeTarget.status)}
        </small>
      </div>
      <div className="recState">{localHostStarting ? ui("正在准备本机服务…", "Starting local service…") : states[status]}</div>
      <strong className="timer">{formatDuration(elapsedSeconds)}</strong>
      {recorder.silenced && <p role="alert">{ui("未采集到声音，请检查系统麦克风是否静音或被占用。", "No sound detected. Check if the microphone is muted or busy.")}</p>}
      <div aria-hidden="true" className={"waves" + (running && !recorder.silenced ? " motion" : "")}>
        {Array.from({ length: 39 }, (_, i) => (
          <i
            key={i}
            style={{
              height:
                running && !recorder.silenced
                  ? 7 + Math.abs(Math.sin(i * 0.79) * Math.cos(i * 0.24)) * 42
                  : 5,
              animationDelay: -i * 0.12 + "s",
            }}
          />
        ))}
      </div>
      <VoiceStatus {...props} detail />
      {!!recorder.evictedClips && (
        <p role="alert">
          {ui("本机缓存已清理", "Removed from cache: ")} {recorder.evictedClips} {ui("段旧录音", " old clips")}
          {recorder.diskEvictions ? ui("，其中 ", ", including ") + recorder.diskEvictions + ui(" 段因空间不足被清理", " removed for low storage") : ""}{ui("。", ".")}
        </p>
      )}
      <div className="recControls">
        {status === "idle" ? (
          <button
            className="startRec"
            disabled={disabled}
            onClick={action.change}
          >
            <Icon name="mic" size={21} />
            {ui("立即录音", "Record now")}
          </button>
        ) : (
          <button
            className="endRec"
            disabled={action.busy}
            onClick={() => action.run(() => controller.stopRecording())}
          >
            <i className="stopMark" />
            {ui("停止录音", "Stop recording")}
          </button>
        )}
      </div>
      {(down || uploading > 0 || queuedClips > 0) && <div className={"streamLine" + (down ? " down" : "")}>
        <b>
          {uploading
            ? ui("正在上传 ", "Uploading ") + uploading + ui(" 段 · 本机保留至送达", " clips · Kept until delivered")
            : queuedClips
              ? ui("本机待补传 ", "Pending upload: ") + queuedClips + ui(" 段 · ", " · ") + formatDuration(queued)
              : ui("离线缓存", "Offline cache")}
        </b>
        <small>
          {!local && ui("后台上传至原中心。", "Uploads to the original hub in the background. ")}
          {ui("最多缓存 12 小时，超出后清理最早片段", "Cache limit 12 hours. Oldest clips removed first.")}
        </small>
      </div>}
      <QueuePanel {...props} locked={action.busy} />
      {(lastError || action.message) && <p role="alert">{lastError || action.message}</p>}
    </div>
  );
}

function queueOwner(snapshot: MobileAppSnapshot, id?: string) {
  const target = snapshot.targets.find((t) => t.id === id);
  if (!target) return ui("未保存的中心", "Unsaved hub");
  if (target.mode === "local") return savedHubName(target.instanceId) || localHubLabel;
  const name = target.label && !/[:/@.]/.test(target.label) ? target.label : ui("远端中心", "Remote hub");
  return name + pairingSuffix(snapshot.targets, target.id);
}

function QueuePanel({ controller, snapshot, manage, locked }: NativeProps & { manage?: boolean; locked?: boolean }) {
  const { recorder, switchingTargetId } = snapshot;
  const { queuedClips, queuedForCurrent: currentQueue = 0, uploading = 0 } = recorder;
  const action = useAction();
  const bridge = controller.device.recorder;
  const [clips, setClips] = useState<PendingRecording[] | null>(null);
  const [selected, select] = useState("");
  useEffect(() => {
    if (manage) setClips(bridge.pendingRecordings?.() ?? null);
  }, [manage, bridge, queuedClips, currentQueue, uploading, recorder.uploadedClips]);
  const chosen = clips?.find((clip) => clip.handle && clip.handle === selected);
  const grants = new Map<string | undefined, Set<number>>();
  for (const clip of clips ?? []) {
    if (!clip.group) continue;
    if (!grants.has(clip.target)) grants.set(clip.target, new Set());
    grants.get(clip.target)!.add(clip.group);
  }
  const describe = (clip: PendingRecording) => [
    new Date(clip.time).toLocaleString(),
    queueOwner(snapshot, clip.target),
    !clip.group ? ui("绑定不完整", "Incomplete binding")
      : (grants.get(clip.target)?.size ?? 0) > 1 && ui("授权 ", "Grant ") + clip.group,
    clip.current && ui("当前绑定", "Current pairing"),
    clip.busy && ui("上传中", "Uploading"),
  ].filter(Boolean).join(" · ");
  const discard = () => action.run(async () => {
    if (!chosen || chosen.busy || !window.confirm(describe(chosen) + "\n" +
      ui("仅删除这段录音在本设备上的待补传副本？删除后无法恢复，中心已有记录不受影响。",
         "Delete only this pending copy from this device? This cannot be undone. Hub records are unaffected."))) return;
    const removed = bridge.discardPendingRecording?.(chosen.handle);
    select("");
    setClips(bridge.pendingRecordings?.() ?? null);
    await controller.refreshDeviceState();
    return removed ? ui("已删除本地待补传副本。", "Local pending copy deleted.")
      : ui("未删除。片段可能正在上传或队列已变化，请重新核对。", "Not deleted. Upload in progress or queue changed. Check again.");
  });
  return (
    <>
      {(manage || queuedClips > 0) && (
        <div className="queueOwners">
          <strong>{ui("本设备待补传 ", "Pending on this device ")}{queuedClips} · {ui("当前绑定 ", "Current pairing ")}{currentQueue}</strong>
          <small>{Object.entries(recorder.queuedByTarget ?? {}).map(([id, n]) =>
            queueOwner(snapshot, id) + " × " + n).join(" · ")}</small>
          {queuedClips > 0 && (
            <p>{ui("网络和原中心恢复接收后，远程录音会自动补传。原授权失效或绑定不完整时，录音留在本机，不会转投。",
              "Remote clips upload automatically when the network and original hub are ready. Missing or expired pairings keep clips on this device.")}</p>
          )}
          {manage && queuedClips > 0 && (clips ? (
            <details>
              <summary>{ui("管理本地副本", "Manage local copies")}</summary>
              <select aria-label={ui("选择要删除的副本", "Choose a copy to delete")} value={chosen?.handle ?? ""}
                onChange={(e) => { select(e.target.value); action.clear(); }}>
                <option value="">{ui("选择要删除的副本", "Choose a copy to delete")}</option>
                {clips.map((clip, i) => (
                  <option key={clip.handle || i} value={clip.handle} disabled={clip.busy || !clip.handle}>
                    {describe(clip)}
                  </option>
                ))}
              </select>
              {chosen && <>
                <p>{describe(chosen)}</p>
                <button className="link danger" disabled={chosen.busy || action.busy || !!switchingTargetId}
                  onClick={discard}>{ui("删除本地待补传副本", "Delete local pending copy")}</button>
              </>}
            </details>
          ) : <p role="alert">{ui("无法读取片段列表。", "Clip list unavailable.")}</p>)}
        </div>
      )}
      {recorder.retryState && <p role="status">{recorder.retryState}</p>}
      {snapshot.activeTarget.mode === "local" && currentQueue > uploading && (
        <button
          className="link signal"
          disabled={locked || action.busy || !!switchingTargetId || recorder.retryState === ui("正在补传…", "Retrying uploads…")}
          onClick={() =>
            action.run(async () => {
              await controller.triggerSync();
              const refreshed = controller.getSnapshot().recorder;
              if ((refreshed.queuedForCurrent ?? refreshed.queuedClips) && !refreshed.retryState)
                return ui("已请求补传，仍有片段排队。请检查原中心和网络。", "Upload requested. Clips still queued. Check original hub and network.");
            })
          }
        >
          {ui("立即补传", "Retry upload")}
        </button>
      )}
      {action.message && <p role="status">{action.message}</p>}
    </>
  );
}

function PendingDialog(props: NativeProps & { close: () => void }) {
  useEffect(() => { void props.controller.refreshDeviceState(); }, [props.controller]);
  return (
    <Modal title={ui("待补传录音", "Pending uploads")} close={props.close}>
      <QueuePanel {...props} manage />
    </Modal>
  );
}

function VoiceSample({ props, close, submitted }: {
  props: NativeProps; close: () => void; submitted: (id: string) => void;
}) {
  const { controller, snapshot, s } = props;
  const { id } = snapshot.activeTarget;
  const instanceId = s.target.instanceId;
  const send = controller.device.voiceSample;
  const prompt = useRead(async (signal) => {
    // Intake pause applies to ordinary upload grants. A verified management action is separate.
    const [text, paused] = await Promise.all([
      s.client.getVoiceSampleText(signal),
      s.canCorrectSpeech ? false : s.client.getRecordingStatus(signal).then(() => false, (error) =>
        error instanceof ApiError && error.status === 503 && error.code === "recording_paused"),
    ]);
    return { ...text, paused };
  }, snapshot.identityScopeKey);
  // The hub supplies a fixed reading passage. Preserve custom prompts verbatim.
  const passage = prompt.data?.sample_text;
  const standard = "以下是录制声纹，不需要保存到记忆。清晨的风吹过街角，路边的小店刚刚开门。我沿着河边慢慢走，看见树影落在水面上。走过那座小桥之后，我停下来听了一会儿鸟叫。";
  const [sample, set] = useState<SampleState>({ state: "idle", elapsed_ms: 0 });
  const [notice, say] = useState("");
  const state = sample.state;
  const command = (action: SampleAction) => {
    try {
      if (!send || !instanceId) throw Error();
      set(send(action, id, instanceId));
      say("");
    } catch {
      say(ui("声纹状态无法核实，请检查当前中心和设备。", "Cannot verify voiceprint. Check hub and device."));
    }
  };
  useEffect(() => {
    if (!send || !instanceId) return;
    command("status");
    return () => {
      try {
        if (send("status", id, instanceId).state !== "uploading") send("discard", id, instanceId);
      } catch {
        /* A changed target is cleaned up by the host. */
      }
    };
  }, [id, instanceId, send]);
  useEffect(() => {
    if (!["recording", "playing", "uploading"].includes(state)) return;
    const timer = setInterval(() => command("status"), 500);
    return () => clearInterval(timer);
  }, [state, id, instanceId, send]);
  const request = useMicIntent(props);
  const start = async () => {
    const warning = await request();
    if (warning) say(warning);
    else command("start");
  };
  useEffect(() => {
    if (state === "submitted" && sample.pending_id && s.canCorrectSpeech) submitted(sample.pending_id);
  }, [state, sample.pending_id, s]);
  return (
    <Modal title={ui("录入声纹", "Record voiceprint")} close={close}>
      <div className="scopeNote">
        <Icon name="server" size={15} />
        {ui("提交到", "Submit to ")} {s.label} {!s.canCorrectSpeech && ui("· 需由记忆中心确认", "· Hub confirmation required")}
      </div>
      {state === "submitted" ? !s.canCorrectSpeech && (
        <p role="status">{ui("样本已提交，等待中心确认。", "Sample submitted for hub review.")}</p>
      ) : (
        <>
          <p>{ui("请在安静处自然朗读，试听后再提交。", "Read naturally in a quiet place. Listen before submitting.")}</p>
          {prompt.data?.paused ? (
            <p role="alert">
              {ui("中心已暂停接收。请由中心所有者在「声音设置 → 高级设置 → 已授权录音设备 → 恢复接收」后重试。", "Intake paused. Ask the hub owner to select Voice settings → Advanced → Authorized recording devices → Resume intake, then retry.")}
              <button className="link" onClick={prompt.reload}>{ui("重试", "Retry")}</button>
            </p>
          ) : prompt.error ? (
            <p role="alert">
              {prompt.error}
              <button className="link" onClick={prompt.reload}>
                {ui("重试", "Retry")}
              </button>
            </p>
          ) : (
            <blockquote>{passage === standard
              ? ui(standard, "This is a voice sample. No need to save it to memory. A morning breeze swept around the corner as the shops opened. I walked slowly along the river, watching the trees reflected in the water. Beyond the little bridge, I stopped to listen to the birds.")
              : passage ?? ui("正在获取朗读内容…", "Loading reading prompt…")}</blockquote>
          )}
          <small>{formatDuration(sample.elapsed_ms / 1000)} {ui("· 3 至 120 秒，未提交的样本关闭后丢弃", "· 3–120 seconds. Closing discards unsubmitted samples.")}</small>
          {state === "recording" && (
            <p className="voiceSampleRecording" role="status">
              <i className="recDot" aria-hidden="true" />
              {ui("正在录制声纹，朗读完毕后点击结束…", "Recording voiceprint… Tap finish when done.")}
            </p>
          )}
          {state === "uploading" && <p role="status">{ui("正在提交，请稍候…", "Submitting…")}</p>}
          {state === "playing" && <p role="status">{ui("正在试听…", "Playing…")}</p>}
          {(notice || sample.error) && <p role="alert">{notice || sample.error}</p>}
          <footer>
            {(state === "idle" || state === "error") && (
              <button className="primary" disabled={!prompt.data || prompt.data.paused} onClick={start}>
                {ui("开始朗读", "Start reading")}
              </button>
            )}
            {state === "recording" && (
              <button className="voiceSampleStop" onClick={() => command("stop")}>
                {ui("结束朗读", "Finish reading")}
              </button>
            )}
            {state === "ready" && (
              <>
                <button className="link" onClick={() => command("play")}>
                  {ui("试听", "Listen")}
                </button>
                <button className="link" onClick={() => command("discard")}>
                  {ui("重录", "Record again")}
                </button>
                <button className="primary" onClick={() => command("upload")}>
                  {ui("提交至中心", "Submit to hub")}
                </button>
              </>
            )}
          </footer>
        </>
      )}
    </Modal>
  );
}

// The native upload counter is device-wide. Track first use per hub and identity instead.
const firstUse = new Set<string>();
function rememberFirst(scope: string) {
  firstUse.add(scope);
  try {
    localStorage.setItem("memobaton:voice:first:" + scope, "1");
  } catch { /* Keep the in-memory marker when storage is unavailable. */ }
}
function seenFirst(scope: string) {
  if (firstUse.has(scope)) return true;
  try {
    return !!localStorage.getItem("memobaton:voice:first:" + scope);
  } catch { return false; }
}

export function Enroll(props: NativeProps) {
  const { controller, snapshot, s } = props;
  if (!controller.device.voiceSample || !props.canRecord || snapshot.switchingTargetId ||
      snapshot.activeTarget.id !== s.target.id || snapshot.activeTarget.baseUrl !== s.target.baseUrl ||
      snapshot.activeTarget.instanceId !== s.target.instanceId) return null;
  return <Enrollment key={s.viewId + ":" + snapshot.identityScopeKey} {...props} />;
}

function Enrollment(props: NativeProps) {
  const { s, snapshot } = props;
  const receiptKey = "memobaton:voice:pending:" + s.preferenceKey;
  const [pending, remember] = useState(() => {
    try { return s.canCorrectSpeech ? localStorage.getItem(receiptKey) : null; }
    catch { return null; }
  });
  const [open, show] = useState(false);
  const [review, inspect] = useState<string>();
  function updateReceipt(id: string | null) {
    remember(id);
    try {
      if (id) localStorage.setItem(receiptKey, id);
      else if (localStorage.getItem(receiptKey) === review) localStorage.removeItem(receiptKey);
    } catch { /* Review remains available in this view. */ }
    window.dispatchEvent(new CustomEvent("memobaton:voice-review", { detail: s.viewId }));
  }
  const [hint, suggest] = useState(false);
  const idle = snapshot.recorder.status === "idle";
  useEffect(() => {
    const scope = s.preferenceKey;
    if (!idle || open) {
      rememberFirst(scope);
      suggest(false);
      return;
    }
    if (pending || !s.canCorrectSpeech || seenFirst(scope) || snapshot.activeTarget.status !== "online") return;
    const ctl = new AbortController();
    void (s.canListTokens ? s.client.getVoiceprintStatus(ctl.signal) : s.client.getSampleProfiles(ctl.signal)).then(({ profiles }) => {
      if (ctl.signal.aborted || seenFirst(scope) || !Array.isArray(profiles)) return;
      rememberFirst(scope);
      suggest(profiles.length === 0);
    }).catch(() => { /* Unknown is not empty. Recording stays available. */ });
    return () => ctl.abort();
  }, [s, idle, open, pending, snapshot.activeTarget.status]);
  return (
    <>
      <button className="enrollButton" disabled={!idle} onClick={() => show(true)}>
        <Icon name="audio-lines" />
        {ui("录入声纹", "Record voiceprint")}
      </button>
      {!idle && <small className="enrollWait">{ui("请先结束录音。", "Stop recording first.")}</small>}
      {hint && idle && !open && (
        <div className="enrollHint" role="status">
          {ui("录入声纹，方便辨认谁在说话。也可以直接开始录音。", "Add a voiceprint to identify speakers, or start recording now.")}
          <button className="square" aria-label={ui("关闭提示", "Dismiss tip")} onClick={() => suggest(false)}>
            <Icon name="x" />
          </button>
        </div>
      )}
      {pending && idle && <button className="link" onClick={() => inspect(pending)}>
        {ui("继续确认上次声纹", "Review last voiceprint")}
      </button>}
      {open && <VoiceSample props={props} close={() => show(false)} submitted={id => {
        updateReceipt(id);
        show(false);
        inspect(id);
      }} />}
      {review && <PendingList key={review} s={s} receipt={review}
        resolved={() => updateReceipt(null)} close={() => inspect(undefined)} />}
    </>
  );
}

const event = "memobaton:recorder-preference";
function subscribe(update: () => void) {
  window.addEventListener(event, update);
  return () => window.removeEventListener(event, update);
}
function useChoice(key: string, defaultValue = false) {
  const enabled = useSyncExternalStore(subscribe, () => {
    try {
      const saved = localStorage.getItem(key);
      return saved === null ? defaultValue : saved === "yes";
    } catch {
      return defaultValue;
    }
  });
  return [
    enabled,
    (value: boolean) => {
      try {
        localStorage.setItem(key, value ? "yes" : "no");
        window.dispatchEvent(new Event(event));
      } catch {
        /* Device storage unavailable. */
      }
    },
  ] as const;
}
const floatingKey = "memobaton:recorder:float";

export function FloatingOption() {
  const [floating, set] = useChoice(floatingKey, true);
  return (
    <div className="line">
      <div>
        {ui("录音悬浮框", "Floating recorder")}<small>{ui("仅本机", "This device only")}</small>
      </div>
      <button
        className="toggle"
        aria-label={ui("录音悬浮框", "Floating recorder")}
        role="switch"
        aria-checked={floating}
        onClick={() => set(!floating)}
      />
    </div>
  );
}

export function RecordingOptions(p: VoiceProps) {
  const [pending, showPending] = useState(false);
  if (!hasRecorder(p) || p.restricted) return null;
  return (
    <>
      {p.snapshot.activeTarget.mode === "remote" && (
        <button className="line" onClick={() => p.go("recorder")}>
          <div>
            {ui("仅作为录音设备", "Recorder only")}<small>{ui("录音与声纹上传至", "Recordings and voiceprints go to ")} {p.s.label}</small>
          </div>
          <Icon name="chevron-right" />
        </button>
      )}
      {p.snapshot.recorder.queuedClips > 0 && (
        <button className="line" onClick={() => showPending(true)}>
          {ui("待补传录音 ·", "Pending uploads ·")} {p.snapshot.recorder.queuedClips} {ui("段", " clips")}<Icon name="chevron-right" />
        </button>
      )}
      {pending && <PendingDialog {...p} close={() => showPending(false)} />}
    </>
  );
}

export function RecorderPanel(props: NativeProps & { close: () => void }) {
  return (
    <Modal title={ui("本机录音", "Local recording")} close={props.close}>
      <Capture {...props} />
      <Enroll {...props} />
      {props.snapshot.recorder.status !== "idle" && (
        <button className="link collapseRec" onClick={props.close}>
          {ui("收起，保留录音状态", "Minimize and keep recording state")}
        </button>
      )}
    </Modal>
  );
}

export function RecorderBar({ open, show, ...props }: NativeProps & { open: boolean; show: (open: boolean) => void }) {
  const [floating] = useChoice(floatingKey, true);
  const showTopBar = !floating || props.only || props.restricted;
  return (
    <>
      {showTopBar && <RecorderIndicator recorder={props.snapshot.recorder} open={() => show(true)} />}
      {open && <RecorderPanel {...props} close={() => show(false)} />}
    </>
  );
}

export function RecorderFloat(props: VoiceProps) {
  const [enabled] = useChoice(floatingKey, true);
  return enabled && !props.only && !props.restricted && hasRecorder(props) ? <FloatingGate {...props} /> : null;
}
function FloatingGate(props: NativeProps) {
  const voiceModule = useStoredSnapshot(
    props.s.voiceSnapshots,
    "voice-module-enabled",
    async (signal) =>
      props.s.canListTokens
        ? ((await props.s.client.getPlugins(signal, { independent: true })).components?.transcription?.enabled ?? true)
        : true,
  );
  if (props.snapshot.recorder.status === "idle" && voiceModule.data !== true) return null;
  return <Floating {...props} />;
}
function Floating(props: NativeProps) {
  const [left, setLeft] = useChoice("memobaton:recorder:left");
  const [open, show] = useState(false);
  const action = useCapture(props);
  const { status, elapsedSeconds, queuedClips, lastError } = props.snapshot.recorder;
  const dragging = useRef(false);
  const origin = useRef(0);
  useEffect(() => {
    if (action.message) show(true);
  }, [action.message]);
  return (
    <>
      <div
        className={"livePill" + (left ? " leftDock" : "") + (status === "recording" ? " running" : "")}
        onKeyDown={(e) => {
          if (e.key === "ArrowLeft" || e.key === "ArrowRight") {
            e.preventDefault();
            setLeft(e.key === "ArrowLeft");
          }
        }}
        onPointerDown={(e) => {
          if (!e.isPrimary || e.button !== 0) return;
          origin.current = e.clientX;
          dragging.current = false;
          (e.target as Element).closest("button")?.setPointerCapture(e.pointerId);
        }}
        onPointerMove={(e) => {
          if (!e.isPrimary || !e.buttons) return;
          if (Math.abs(e.clientX - origin.current) > 10) dragging.current = true;
          if (dragging.current)
            e.currentTarget.style.transform = "translateX(" + (e.clientX - origin.current) + "px)";
        }}
        onPointerUp={(e) => {
          e.currentTarget.style.transform = "";
          if (dragging.current) setLeft(e.clientX < innerWidth / 2);
        }}
        onPointerCancel={(e) => {
          e.currentTarget.style.transform = "";
        }}
        onClickCapture={(e) => {
          if (dragging.current && e.detail) {
            e.stopPropagation();
            dragging.current = false;
          }
        }}
      >
        <button
          className="recQuick"
          aria-label={commands[status]}
          disabled={action.busy}
          onClick={action.change}
        >
          {status !== "idle" ? <i className="stopMark" /> : <Icon name="mic" size={19} />}
        </button>
        <button className="recDetail" aria-label={ui("录音详情与结束录音", "Recording details and stop")} onClick={() => show(true)}>
          {status === "idle" ? (
            lastError ? (
              ui("请检查", "Check status")
            ) : queuedClips ? (
              ui("待补传", "Pending upload")
            ) : (
              ui("录音", "Recording")
            )
          ) : (
            <>
              <span>{formatDuration(elapsedSeconds)}</span>
              <small>{states[status]}</small>
            </>
          )}
        </button>
      </div>
      {open && (
        <Modal title={ui("本机录音", "Local recording")} close={() => show(false)}>
          <Capture {...props} />
          <Enroll {...props} />
          <output>{action.message}</output>
        </Modal>
      )}
    </>
  );
}
