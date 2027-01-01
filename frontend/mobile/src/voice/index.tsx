import { Bell } from "lucide-react";
import { ui } from "../../../shared/src/ui.ts";
import { useEffect, useState } from "react";
import type { MobileSession } from "../session";
import { Activity } from "../../../shared/ui/Activity";
import { Modal } from "../../../shared/ui/Modal";
import { Icon } from "../../../shared/ui/Visual";
import { useSnapshot } from "../../../shared/ui/hooks";
import { PendingVoiceprints } from "../../../shared/ui/PendingVoiceprints";
import { RecognitionRetry } from "../../../shared/ui/RecognitionRetry";
import { Back } from "../navigation";
import type { MobileAppController, MobileAppSnapshot } from "../state/appController";
import { Capture, Enroll, FloatingOption, hasRecorder, RecorderPanel } from "./Recorder";
import "./voice.css";
import { VoiceStatus } from "./VoiceStatus";
export { VoiceStatus };

export { RecordingOptions, RecorderFloat, RecorderBar, FloatingOption, hasRecorder } from "./Recorder";

export type VoiceProps = {
  s: MobileSession;
  controller: MobileAppController | null;
  snapshot: MobileAppSnapshot | null;
  only: boolean;
  go: (page: string, origin?: "shortcut") => void;
  admin?: boolean;
  canRecord?: boolean;
  restricted?: boolean;
  hidden: ReadonlySet<string>;
  hide: (key: string, label: string) => void;
};

function Alerts({ s, go }: VoiceProps) {
  const [opened, show] = useState(false);
  const [queued, setQueued] = useState<number>();
  const status = useSnapshot(s, "voiceprint", (a) => s.client.getVoiceprintStatus(a));
  useEffect(() => {
    const changed = (event: Event) => {
      if ((event as CustomEvent).detail === s.viewId) status.reload();
    };
    window.addEventListener("memobaton:voice-review", changed);
    return () => window.removeEventListener("memobaton:voice-review", changed);
  }, [s]);
  const failed = useSnapshot(s, "failures", (a) => s.client.getTranscriptionFailures(a));
  const count = (status.data?.pending_count ?? 0) + (failed.data?.items.length ?? 0);
  return (
    <>
      <button className="gear" aria-label={ui("声音设置", "Voice settings")} onClick={() => go(ui("声音设置", "Voice settings"))}>
        <Icon name="settings-2" />
        {ui("设置", "Settings")}
      </button>
      {count > 0 && (
        <button className="issueBubble" aria-label={ui("语音提醒 ", "Voice alerts ") + count + ui(" 条", " items")} onClick={() => show(true)}>
          <Bell aria-hidden="true" size={19} /><span>{count > 99 ? "99+" : count}</span>
        </button>
      )}
      {opened && (
        <Modal title={ui("语音提醒", "Voice alerts")} close={() => show(false)}>
          {status.error && <p role="alert">{status.error}</p>}
          <PendingVoiceprints s={s} count={status.data?.pending_count} refresh={status.reload} />
          {queued != null && <p role="status">{ui("录音 #", "Recording #")}{queued} {ui("已加入队列，稍后刷新核对结果。", "Queued. Refresh later for results.")}</p>}
          {failed.error && <p role="alert">{failed.error}</p>}
          {failed.data?.items.map((item) => (
            <div className="line" key={item.audio_id}>
              <div>
                {ui("录音 #", "Recording #")}{item.audio_id}
                <small>{item.stage === "speaker" ? ui("说话人区分失败", "Speaker detection failed") : ui("转写失败", "Transcription failed")}</small>
              </div>
              <RecognitionRetry
                s={s}
                id={item.audio_id}
                changed={() => {
                  setQueued(item.audio_id);
                  failed.reload();
                }}
              />
            </div>
          ))}
        </Modal>
      )}
    </>
  );
}

function RecorderOnly(props: VoiceProps) {
  const { go, restricted } = props;
  return (
    <div className="micShell">
      <div className="micTop">
        <img src="./logo.png" width="28" height="28" alt="" />
        <h1 id="content">{ui("仅录音", "Recorder only")}</h1>
      </div>
      {hasRecorder(props) ? (
        <>
          <Capture {...props} />
          <div className="voiceEnroll">
            <Enroll {...props} />
          </div>
        </>
      ) : (
        <p>{ui("请使用已授权的 Android 客户端录音。", "Record in an authorized Android app.")}</p>
      )}
      <small className="micPrivacy">
        {restricted ? ui("仅可上传录音和声纹，无法查看记忆。", "Audio and voiceprint uploads only. No memory access.") : ui("仅录音页面不显示中心记忆。", "Hub memories are hidden in recorder mode.")}
      </small>
      {!restricted && (
        <button className="link" onClick={() => go("directory")}>
          {ui("退出仅录音", "Exit recorder mode")}
        </button>
      )}
      <button className="link" onClick={() => go("centers")}>
        {ui("切换记忆中心", "Switch hub")}
      </button>
    </div>
  );
}

function LocalSettings() {
  const [open, show] = useState(false);
  return (
    <>
      <button className="gear" aria-label={ui("声音设置", "Voice settings")} onClick={() => show(true)}>
        <Icon name="settings-2" />
        {ui("设置", "Settings")}
      </button>
      {open && (
        <Modal title={ui("声音设置", "Voice settings")} close={() => show(false)}>
          <FloatingOption />
        </Modal>
      )}
    </>
  );
}

export function Voice(props: VoiceProps) {
  const [open, show] = useState(false);
  const { s, go, only, restricted, admin, hidden, hide } = props;
  if (only || restricted) return <RecorderOnly {...props} />;
  return (
    <>
      <div className="top">
        <Back />
        <h1>{ui("语音整理", "Voice summaries")}</h1>
        <div className="tools">
          <button className="search" onClick={() => go("search")}>
            <Icon name="search" />
            {ui("搜索记忆", "Search memories")}
          </button>
          {admin && (
            <button className="gear" aria-label={ui("人物", "People")} onClick={() => go("people", "shortcut")}>
              <Icon name="users" />
            </button>
          )}
          {admin ? <Alerts {...props} /> : hasRecorder(props) && <LocalSettings />}
        </div>
      </div>
      <div className="captureRow">
        {hasRecorder(props) ? (
          <>
            <button className="primary" onClick={() => show(true)}>
              <Icon name="mic" />
              {props.snapshot.recorder.status === "idle" ? ui("用本机录音", "Record here") : ui("查看本机录音", "View local recording")}
            </button>
            {s.target.mode === "remote" && props.snapshot.recorder.status === "idle" &&
              <small>{ui("本机采集，上传至 ", "Recorded here, sent to ")}{s.label}</small>}
            {open && <RecorderPanel {...props} close={() => show(false)} />}
          </>
        ) : (!s.canPlaySpeech || props.controller) && (
          <small>{!s.canPlaySpeech ? ui("仅可查看获准的转写，原音限本人管理设备。", "Authorized transcripts only. Audio requires a personal management device.") : ui("当前身份没有录音上传权限", "Recording upload not allowed")}</small>
        )}
      </div>
      {!open && <VoiceStatus {...props} />}
      <div className="voiceTimeline" data-admin={!!admin}>
        <Activity s={s} go={go} page={ui("语音整理", "Voice summaries")} audioHint="" hidden={hidden} hide={hide} />
      </div>
    </>
  );
}
