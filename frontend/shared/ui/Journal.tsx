import { CloudFields, validCloudUrl } from "./CloudSpeech";
import { ui } from "../../shared/src/ui.ts";
import { errorText } from "./hooks";
import { usePlayback } from "./usePlayback";
import { useState } from "react";
import { ApiError } from "@memobaton/shared";
import type { Session } from "./session";

function recordingErrorText(err: unknown, mode: "play" | "delete"): string {
  if (err instanceof ApiError) {
    if (err.status === 0) return errorText(err);
    if (err.status === 401 || err.status === 403) {
      return mode === "delete"
        ? ui("权限不足：仅所有者可删除录音", "Only owners can delete recordings.")
        : ui("原音仅限所有者和本人管理设备回听。请核对当前中心与身份。", "Only owners and personal management devices can play audio. Check hub and identity.");
    }
    if (err.status === 404) {
      return mode === "delete" ? ui("未找到该录音或关联文件已被移除", "Recording missing or file removed") : ui("录音文件不存在或无权访问", "Audio missing or access denied");
    }
    if (err.status === 413 || err.code === "recording_mismatch") {
      return ui("无法安全分段播放，请检查中心是否支持音频分段和 PCM WAV 格式。仍可查看转写。", "Cannot play segments safely. Check hub support for ranges and PCM WAV. Transcript still available.");
    }
    if (err.status === 416) {
      return ui("请求的音频区间无效", "Invalid audio range");
    }
    return mode === "delete" ? ui("删除失败 · ", "Delete failed · ") + err.status : ui("加载录音失败 · ", "Cannot load recording · ") + err.status;
  }
  return mode === "delete" ? ui("删除录音失败，请检查网络或权限", "Cannot delete recording. Check connection or access.") : ui("无法加载录音音频", "Cannot load audio");
}

export function RecordingControls({
  s,
  audioId,
  hasAudio,
  playbackOnly,
  onDeleted,
  onRetranscribed,
}: {
  s: Session;
  hasAudio?: boolean;
} & (
  | {
      audioId?: number;
      playbackOnly: { start?: number | null; inline?: boolean; segmentId?: number };
      onDeleted?: never;
    }
  | {
      audioId: number;
      playbackOnly?: never;
      onDeleted: (audioId: number, deletedSegments: number, missingFile: boolean) => void;
    }
) & { onRetranscribed?: (segmentsCount: number) => void }) {
  const [deleting, setDeleting] = useState(false);
  const [cloudOpen, setCloudOpen] = useState(false);
  const [cloud, setCloud] = useState({ baseUrl: "", model: "whisper-1", apiKey: "" });
  const [cloudConsent, setCloudConsent] = useState(false);
  const [cloudBusy, setCloudBusy] = useState(false);
  const [error, setError] = useState("");
  const { element, loading, stop, toggle } = usePlayback(
    s,
    audioId,
    playbackOnly?.start ?? 0,
    !!playbackOnly?.inline,
    (e) => setError(e ? recordingErrorText(e, "play") : ""),
    playbackOnly?.segmentId,
  );

  if (!s.canPlaySpeech) return <small>{ui("当前授权仅可查看转写文字，无法回听原音。", "Transcript access only. Audio playback unavailable.")}</small>;

  async function handleDelete() {
    if (audioId == null || !onDeleted || !confirm(ui("删除这段录音及其关联的转写文本？此操作不可撤销。", "Delete this recording and its transcript permanently?"))) {
      return;
    }
    setDeleting(true);
    setError("");
    try {
      const res = await s.client.deleteRecording(audioId);
      stop();
      onDeleted(audioId, res.deleted_segments, res.audio_file_missing);
    } catch (err) {
      setError(recordingErrorText(err, "delete"));
    } finally {
      setDeleting(false);
    }
  }

  async function handleCloudRetranscribe() {
    if (!cloudConsent) {
      setError(ui("请先勾选确认同意上传此段录音到外部云端进行转写。", "Consent to uploading this recording for cloud transcription first."));
      return;
    }
    if (!validCloudUrl(cloud.baseUrl)) {
      setError(ui("请先填写云端转写 API 地址（如 https://api.openai.com/v1）。", "Enter a cloud transcription API URL such as https://api.openai.com/v1."));
      return;
    }
    if (audioId == null) return;
    setCloudBusy(true);
    setError("");
    try {
      const res = await s.client.retranscribeRecording(audioId, {
        provider: "cloud",
        cloud_consent: true,
        base_url: cloud.baseUrl.trim(),
        model: cloud.model.trim() || "whisper-1",
        api_key: cloud.apiKey.trim() || undefined,
      });
      setCloudOpen(false);
      setCloudConsent(false);
      setCloud({ ...cloud, apiKey: "" });
      onRetranscribed?.(res.segments_count);
      if (res.speaker_failed) setError(ui("转写已保存，部分发言未能区分说话人。可在语音识别设置中本地重试。", "Transcript saved. Some speakers are unknown. Retry locally in speech settings."));
    } catch (err) {
      setCloudConsent(false);
      if (err instanceof ApiError && err.status === 0) {
        setError(errorText(err));
      } else if (err instanceof ApiError && err.code === "segment_protected") {
        setError(ui("已有人工修订或待确认的说话人，已保留原转写。", "Kept the original transcript because of manual edits or unconfirmed speakers."));
      } else if (err instanceof ApiError && err.code === "cloud_consent_required") {
        setError(ui("宿主拒绝：必须明确授权外发后才能使用云端重新识别。", "The host requires explicit consent for cloud transcription."));
      } else {
        setError(
          err instanceof ApiError
            ? ui("重新识别失败 · ", "Transcription failed · ") + (err.code || err.status)
            : ui("无法重新识别，请检查接入点和网络。", "Cannot transcribe. Check endpoint and connection."),
        );
      }
    } finally {
      setCloudBusy(false);
    }
  }

  return (
    <div className="recording-controls">
      <div className="row">
        {playbackOnly?.inline && !error && (loading || element) ? (
          loading && <small>{ui("加载音频…", "Loading audio…")}</small>
        ) : hasAudio ? (
          <>
            <button type="button" disabled={loading || deleting || cloudBusy} onClick={() => void toggle()}>
              {loading ? ui("加载音频…", "Loading audio…") : element ? ui("收起音频", "Collapse audio") : ui("播放录音", "Play recording")}
            </button>
            {s.canListTokens && !playbackOnly && (
              <button
                type="button"
                disabled={loading || deleting || cloudBusy}
                onClick={() => {
                  if (!cloudOpen && s.cloudSpeech) setCloud(s.cloudSpeech);
                  setCloudOpen((v) => !v);
                  setCloudConsent(false);
                  setError("");
                }}
              >
                {ui("云端重新识别", "Transcribe in cloud")}
              </button>
            )}
          </>
        ) : (
          <small>{ui("音频文件不可用", "Audio unavailable")}</small>
        )}
        {s.canListTokens && !playbackOnly && (
          <button
            type="button"
            className="danger"
            aria-label={ui("删除录音与转写", "Delete recording and transcript")}
            disabled={deleting || loading || cloudBusy}
            onClick={() => void handleDelete()}
          >
            {deleting ? ui("删除中…", "Deleting…") : ui("删除", "Delete")}
          </button>
        )}
      </div>
      {cloudOpen && (
        <div className="inline-edit" data-testid="cloud-retranscribe-dialog">
          <div className="visibility-banner is-warn" style={{ marginBottom: 8 }}>
            <strong>{ui("外发隐私提示", "Cloud privacy notice")}</strong>
            <span>
              {ui("确认后将把录音 #", "Confirm to upload recording #")}{audioId} {ui("上传至所填云端兼容接口（OpenAI Whisper 格式）重新转写，并替换本条录音的当前转写片段。", " to the specified Whisper-compatible cloud API and replace its current transcript.")}
            </span>
          </div>
          <fieldset disabled={cloudBusy}>
            <CloudFields s={s} value={cloud} change={next => {
              setCloud(next);
              setCloudConsent(false);
            }} />
            <label className="check-item">
              <input
                type="checkbox"
                checked={cloudConsent}
                onChange={(e) => setCloudConsent(e.target.checked)}
              />
              <small>{ui("我已了解上传风险，明确同意将这段录音发送到上述云端接口重新识别。", "I understand the risks and agree to send this recording to the cloud API above for transcription.")}</small>
            </label>
            <div className="row">
              <button
                type="button"
                className="primary"
                disabled={!cloudConsent || !validCloudUrl(cloud.baseUrl)}
                onClick={() => void handleCloudRetranscribe()}
              >
                {cloudBusy ? ui("识别中…", "Transcribing…") : ui("确认上传并重新识别", "Upload and transcribe")}
              </button>
              <button type="button" onClick={() => setCloudOpen(false)}>
                {ui("取消", "Cancel")}
              </button>
            </div>
          </fieldset>
        </div>
      )}
      {element}
      {error && <small className="recording-error">{error}</small>}
    </div>
  );
}
