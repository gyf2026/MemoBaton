import { CloudSettings } from "./CloudSpeech";
import { language, ui } from "../../shared/src/ui.ts";
import { useEffect, useState } from "react";
import { ApiError, backendAddressKind, type PluginsStatusResponseShape } from "@memobaton/shared";
import { Icon } from "./Visual";
import { GlossarySection } from "./GlossarySection";
import { VoiceprintIntake } from "./People";
import {
  formatBytes,
  formatLocalTime,
  fullLocalTime,
  summarizeVoiceStatus,
  isOrganizeModelReady,
} from "./domain";
import { useAction, useRead } from "./hooks";
import type { Session } from "./session";
import { RecognitionRetry } from "./RecognitionRetry";
import { voiceModels } from "./voiceModels";
import "./speech.css";

type Props = {
  s: Session;
  go: (page: string) => void;
  plugins?: PluginsStatusResponseShape;
  pluginsPending: boolean;
  pluginError?: string;
  changed: () => void;
};

function Toggle({
  label,
  enabled,
  busy,
  toggle,
}: {
  label: string;
  enabled?: boolean;
  busy: boolean;
  toggle: () => void;
}) {
  if (enabled == null) return <small>—</small>;
  return (
    <button
      className="toggle"
      role="switch"
      aria-label={label}
      aria-checked={enabled}
      disabled={busy}
      onClick={toggle}
    />
  );
}

function transientJobError(error: unknown) {
  if (error instanceof ApiError)
    return error.status >= 500 || error.status === 408 || error.status === 429 ||
      (error.status === 0 && error.code === "network_error");
  return error instanceof TypeError && /fetch|network/i.test(error.message);
}

export function VoiceSettings({ s, go, plugins, pluginsPending, pluginError, changed }: Props) {
  const client = s.client;
  const scope = String(s.viewId);
  const failures = useRead((a) => client.getTranscriptionFailures(a), scope, true);
  const guided = useRead((a) => client.getGuidedSettings(a), scope, true);
  const llm = useRead((a) => client.getLlmStatus(a), scope);
  const catalog = useRead((a) => client.getResourceCatalog(language, a), scope, true);
  const jobs = useRead((a) => client.getResourceJobs(a), scope, transientJobError);
  const reception = useRead(async (a) => {
    const { listening } = await client.getSettings(a);
    const paused = (listening as { paused?: boolean } | undefined)?.paused;
    if (typeof paused !== "boolean") throw Error(ui("无法读取录音接收状态", "Cannot read recording intake status"));
    return paused;
  }, scope, true);
  const sources = useRead(async a => s.canListTokens ? client.listIntakeSources(a) : undefined, scope, true);
  const [showSources, expandSources] = useState(false);
  const intakeAction = useAction();
  const action = useAction();
  const components = plugins?.components;
  const voice = summarizeVoiceStatus(components, plugins?.low_power);
  const [days, setDays] = useState<string>();
  const [queued, setQueued] = useState<number>();
  // Bridge the render between the final job response and the plugin status refresh.
  const [runningScope, setRunningScope] = useState<string>();
  const models = voiceModels(catalog.data?.models, jobs.data?.jobs);
  const active = models.some(m => m.active);
  const failed = models.some(m => m.failed);
  const checking = pluginsPending || jobs.pending || jobs.transient || runningScope === scope;
  const local = s.target.mode === "local" || (!s.mobile && backendAddressKind(s.target.baseUrl) === "loopback");
  const rows = (sources.data?.items ?? []).map(source => ({
    source,
    label: source.local ? (local ? ui("本机", "This device") : ui("中心本机", "Hub device"))
      : source.label.trim() || source.name,
  }));
  const labelCounts = new Map<string, number>();
  for (const { label } of rows) labelCounts.set(label, (labelCounts.get(label) ?? 0) + 1);

  // useRead cancels superseded reads, including foreground reads overtaken by a write.
  useEffect(() => {
    if (!showSources) return;
    function reload() {
      if (document.hidden) return;
      reception.reload();
      sources.reload();
    }
    reload();
    window.addEventListener("focus", reload);
    window.addEventListener("pageshow", reload);
    document.addEventListener("visibilitychange", reload);
    return () => {
      window.removeEventListener("focus", reload);
      window.removeEventListener("pageshow", reload);
      document.removeEventListener("visibilitychange", reload);
    };
  }, [showSources, scope]);
  const recognitionStatus = !voice.enabled || voice.paused ? voice.detail
    : jobs.error ? ui("无法确认模型状态", "Model status unavailable")
    : jobs.transient ? ui("重查进度中…", "Retrying check…")
    : active ? ui("模型准备中…", "Preparing models…")
    : failed ? ui("部分模型准备失败", "Model setup failed")
    : checking ? ui("正在确认识别状态…", "Checking recognition…")
    : components?.transcription?.restart_required || components?.voiceprint?.restart_required
      ? ui("需要重启识别服务", "Recognition service restart required")
    : !voice.asrReady ? ui("转写服务尚未就绪", "Transcription service not ready")
    : !voice.ready ? voice.detail
    : local ? ui("本地模型已就绪", "Local model ready") : ui("远端模型已就绪", "Remote model ready");
  const enabled = components?.transcription?.enabled;
  const paused = reception.data;
  const devices = ui("已授权录音设备", "Authorized recording devices");
  const resumeIntake = ui("恢复接收", "Resume intake");
  const disabled = components?.capture_http?.enabled === false;
  const recovering = intakeAction.busy || reception.pending || sources.pending;
  const retention = Number(days);
  function refresh() {
    setQueued(undefined);
    changed();
    jobs.reload();
    failures.reload();
    catalog.reload();
    reception.reload();
    sources.reload();
    guided.reload();
  }
  useEffect(() => {
    if (jobs.pending) return;
    if (active || jobs.transient) {
      if (active) setRunningScope(scope);
      const id = setTimeout(jobs.reload, 2500);
      return () => clearTimeout(id);
    }
    if (runningScope === scope) {
      setRunningScope(undefined);
      if (!jobs.data) return;
      changed();
      catalog.reload();
      failures.reload();
    }
  }, [scope, jobs.pending, jobs.transient, jobs.data, active, runningScope]);
  function recognition(next: boolean) {
    void action.run(async () => {
      try {
        const result = await client.setSpeechRecognition(next);
        if (!result.ok) return ui("请求未完成，请刷新后核对识别状态。", "Request incomplete. Refresh to verify recognition status.");
      } finally {
        refresh();
      }
    });
  }
  function toggleMic() {
    const current = components?.mic?.enabled;
    if (current == null) return;
    void action.run(async () => {
      try {
        const result = current ? await client.disablePlugin("mic") : await client.enablePlugin("mic");
        if (!result.ok) return ui("录音设置未生效，请刷新后重试。", "Recording settings inactive. Refresh and retry.");
        // First use already prepares local speech. Only the explicit off → on
        // gesture may change a previous recording-only preference.
        if (!current && enabled === false && !result.plugins?.components?.transcription?.enabled) {
          const speech = await client.setSpeechRecognition(true);
          if (!speech.ok) return ui("录音已开启，请检查语音识别状态。", "Recording enabled. Check recognition status.");
        }
      } finally {
        refresh();
      }
    });
  }
  const error = pluginError || guided.error || jobs.error || catalog.error;
  return (
    <div className="duo speech-settings">
      <div>
        <section className="box settings">
          <h2>
            <Icon name="audio-lines" size={19} />
            {ui("录音与识别", "Recording and recognition")}
            <button className="link" onClick={refresh} disabled={action.busy}>
              <Icon name="refresh-cw" size={15} />
              {ui("刷新", "Refresh")}
            </button>
          </h2>
          <div className="line">
            <div>
              {ui("录音", "Recording")}<small>{ui("开启中心麦克风时默认开启语音识别，可单独关闭。", "Turning on the hub microphone also enables recognition. You can turn recognition off separately.")}</small>
            </div>
            <Toggle
              label={ui("录音", "Recording")}
              enabled={components?.mic?.enabled}
              busy={action.busy}
              toggle={toggleMic}
            />
          </div>
          <div className="line">
            <div>
              {ui("语音识别", "Speech recognition")}
              <small role="status">
                {enabled != null && <strong>{recognitionStatus} · </strong>}
                {s.mobile
                  ? ui("关闭后仍可录音。", "Recording still works when off.")
                  : ui("自动转写并区分说话人。关闭后仍可录音。", "Transcribe and distinguish speakers. Recording still works when off.")}
              </small>
              {voice.paused ? (
                <button className="link" onClick={() => go(ui("系统设置", "System settings"))}>
                  {ui("查看低功耗设置", "Power settings")}
                </button>
              ) : voice.enabled && !checking && jobs.data && !active && (failed || (!catalog.pending && !voice.ready)) && (
                <button className="link" disabled={action.busy} onClick={() => recognition(true)}>
                  {failed ? ui("重试准备模型", "Retry model setup") : ui("重新准备模型", "Prepare model again")}
                </button>
              )}
            </div>
            <Toggle
              label={ui("语音识别", "Speech recognition")}
              enabled={enabled}
              busy={action.busy}
              toggle={() => recognition(!enabled)}
            />
          </div>
          {models.filter(model => model.active || model.failed).map(model => (
            <div className="line model-progress" key={model.id}>
              <div>
                {model.purpose} · {model.name}
                <small>{model.status}</small>
              </div>
            </div>
          ))}
          {error && <p role="alert">{error}</p>}
          {action.message && <p role="status">{action.message}</p>}
          <div className="line">
            <div>
              {ui("自动整理", "Auto organization")}
              <small>
                {llm.error ||
                  (isOrganizeModelReady(llm.data)
                    ? ui("使用已启用的整理模型。", "Uses the active organization model.")
                    : ui("可先开启，配置并授权模型后才会整理。", "Runs only after model setup and authorization."))}
              </small>
              <button className="link" onClick={() => go(ui("智能整理设置", "Organization settings"))}>
                {ui("智能整理设置", "Organization settings")}
                <Icon name="chevron-right" size={14} />
              </button>
            </div>
            <Toggle
              label={ui("自动整理", "Auto organization")}
              enabled={guided.data?.auto_organize}
              busy={action.busy}
              toggle={() => {
                const next = !guided.data?.auto_organize;
                void action.run(async () => {
                  const current = await client.getGuidedSettings();
                  if (current.auto_organize !== next)
                    await client.updateGuidedSettings({ ...current, auto_organize: next });
                  guided.reload();
                });
              }}
            />
          </div>
        </section>
        {s.canListTokens && <GlossarySection s={s} />}
        <section className="box settings">
          <h2>
            <Icon name="users" />
            {ui("声纹管理", "Manage voiceprints")}
          </h2>
          <p>{s.mobile
            ? ui("自动匹配声纹不能确认身份。", "Voice matches do not confirm identity.")
            : ui("识别时会尝试匹配已登记的声纹。自动匹配不会确认身份。", "Tries to match registered voiceprints. Automatic matches do not confirm identity.")}</p>
          <VoiceprintIntake s={s} go={go} statusKey={voice.detail} />
          <button className="line" onClick={() => go(ui("人物", "People"))}>
            {ui("查看已登记的声纹", "View voiceprints")}
            <Icon name="chevron-right" />
          </button>
        </section>
        <section className="box settings">
          <h2>
            <Icon name="refresh-cw" />
            {ui("识别失败与重试", "Failures and retries")}
          </h2>
          {queued != null && <p role="status">{ui("录音 #", "Recording #")}{queued} {ui("已加入本地识别队列，稍后刷新查看结果。", "Queued locally. Refresh later for results.")}</p>}
          {failures.error && <p role="alert">{failures.error}</p>}
          {failures.data?.items.map((item) => (
            <div className="line" key={item.audio_id}>
              <div>
                {ui("录音 #", "Recording #")}{item.audio_id} · {item.stage === "speaker" ? ui("说话人区分失败", "Speaker detection failed") : ui("转写失败", "Transcription failed")}
                <small title={fullLocalTime(item.failed_at)}>{formatLocalTime(item.failed_at)}</small>
              </div>
              <RecognitionRetry
                s={s}
                id={item.audio_id}
                changed={() => {
                  setQueued(item.audio_id);
                  failures.reload();
                }}
              />
            </div>
          ))}
          {failures.data && !failures.data.items.length && <p>{ui("暂无识别失败记录。", "No recognition failures.")}</p>}
          {!!failures.data?.items.length && (
            <small>{s.mobile
              ? ui("本地重试，不外发。人工修订后不可重试。", "Local retry only. Unavailable after manual edits.")
              : ui("重试在当前记忆中心本地执行，不会外发。已人工修订的录音不能重新识别。", "Retries run locally on this hub. Edited recordings cannot be retried.")}</small>
          )}
        </section>
      </div>
      <div>
        <section className="box settings">
          <h2>
            <Icon name="sliders-horizontal" />
            {ui("高级设置", "Advanced")}
          </h2>
          <div className="line">
            <div>
              {ui("执行位置 ·", "Runs on ·")} {s.label}
              <small>{ui("可用空间", "Free space")} {formatBytes(catalog.data?.free_bytes)}</small>
            </div>
          </div>
          <CloudSettings s={s} />
          <button className="line" onClick={() => go(ui("系统设置", "System settings"))}>
            {ui("资源包与版本管理", "Packages and versions")}
            <Icon name="chevron-right" />
          </button>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              if (!days?.trim() || !Number.isFinite(retention)) return;
              void action.run(async () => {
                const current = await client.getGuidedSettings();
                const saved = await client.updateGuidedSettings({
                  ...current,
                  audio_retention_days: retention,
                });
                setDays(undefined);
                guided.reload();
                return saved.audio_retention_days === retention
                  ? ui("音频保留策略已更新", "Audio retention updated")
                  : ui("请刷新后核对保留天数。", "Refresh to check retention.");
              });
            }}
          >
            <label className="compactSetting">
              <span>{ui("音频保留天数", "Keep audio for days")}<span>{ui("（0 表示长期保留）", " (0 = indefinitely)")}</span></span>
              <input
                required
                type="number"
                min={0}
                max={3650}
                value={days ?? guided.data?.audio_retention_days ?? ""}
                onChange={(e) => setDays(e.currentTarget.value)}
                disabled={action.busy || !guided.data}
              />
            </label>
            <small>{ui("超过保留期时可能清理录音文件，已有转写保留。", "Expired recordings may be deleted. Transcripts remain.")}</small>
            <button
              className="link"
              disabled={action.busy || !days?.trim() || !Number.isFinite(retention)}
            >
              {ui("保存保留天数", "Save retention")}
            </button>
          </form>
          {s.canListTokens && <>
            <button className="line" aria-expanded={showSources} onClick={() => expandSources(!showSources)}>
              {devices} {sources.data?.items.length ?? "—"}
              <Icon name={showSources ? "chevron-up" : "chevron-down"} />
            </button>
            {showSources && <>
              {disabled && <small>{ui("中心已停用录音接收组件", "Recording intake is disabled on the hub")}</small>}
              {reception.error && <small role="alert">{reception.error}</small>}
              {sources.error && <small role="alert">{sources.error}</small>}
              {/* Existing pauses require an explicit owner action. Never change a grant or plugin here. */}
              {paused && <div className="line">
                <div>{ui("中心已暂停接收", "Hub intake paused")}</div>
                {!disabled && <button className="link" disabled={recovering}
                  onClick={() => intakeAction.run(async () => {
                    await client.setListeningPaused(false);
                    reception.reload();
                  })}>{resumeIntake}</button>}
              </div>}
              {rows.map(({ source, label }) => {
                const detail = (labelCounts.get(label) ?? 0) > 1 && label !== source.name ? source.name : "";
                return <div className="line" key={source.name}>
                  <div>{label}{detail && <small>{detail}</small>}
                    {source.paused && <small>{ui("此设备已暂停接收", "Intake paused for this device")}</small>}
                  </div>
                  {source.paused && paused === false && !disabled &&
                    <button className="link" disabled={recovering}
                      aria-label={[resumeIntake, label, detail].filter(Boolean).join(" · ")}
                      onClick={() => intakeAction.run(async () => {
                        await client.setIntakePaused(source.name, false);
                        sources.reload();
                      })}>{resumeIntake}</button>}
                </div>;
              })}
              {intakeAction.message && <output role="status">{intakeAction.message}</output>}
            </>}
          </>}
        </section>
      </div>
    </div>
  );
}
