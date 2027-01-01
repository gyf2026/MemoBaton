import { ui } from "../../../shared/src/ui.ts";
import type { PluginsStatusResponseShape, ResourceJob } from "../sdk/index.ts";
import { speechRecognitionState } from "../sdk/index.ts";

type AudioCounts = {
  audio?: number;
  audio_transcription_queue?: number;
  transcription_failures?: number;
  segments?: number;
};

// These are visibility-scoped totals, not a receipt or a transcript for any particular clip.
export function processingStatus(
  counts?: AudioCounts,
  plugins?: Pick<PluginsStatusResponseShape, "components" | "low_power">,
  jobs: ResourceJob[] = [],
) {
  const audio = counts?.audio ?? 0;
  const pending = counts?.audio_transcription_queue ?? 0;
  const failures = counts?.transcription_failures ?? 0;
  const segments = counts?.segments ?? 0;
  if (!audio && !pending && !failures) return null;
  const state = speechRecognitionState(plugins?.components, plugins?.low_power);
  const recent = new Map<string, ResourceJob>();
  for (const job of jobs) {
    const old = recent.get(job.resource_id);
    if (job.feature === "recording" && (!old || Date.parse(job.updated_at) >= Date.parse(old.updated_at)))
      recent.set(job.resource_id, job);
  }
  const tasks = [...recent.values()];
  const running = tasks.some((t) => t.status === "running" || t.status === "queued");
  const failed = tasks.filter((t) => t.status === "failed");
  const errors = [
    ...failed.map((t) => t.error || t.message),
    plugins?.components?.transcription?.last_error,
    plugins?.components?.voiceprint?.last_error,
  ].filter(Boolean);
  const dependency = errors.some((e) => /missing_dependency|libsherpa|onnxruntime|动态库|运行库/i.test(e!));
  const backlog = [
    pending ? ui("待转写 ", "Awaiting transcription: ") + pending + ui(" 段", " clips") : "",
    failures ? ui("识别失败 ", "Recognition failed: ") + failures + ui(" 段", " clips") : "",
  ]
    .filter(Boolean)
    .join(" · ");
  let message = "";
  if (plugins?.components?.transcription) {
    if (!state.enabled) message = ui("语音识别已关闭，录音仍会保留。", "Speech recognition off. Recordings are still saved.");
    else if (state.paused) message = ui("低功耗模式已暂停识别。", "Recognition paused to save power.");
    else if (!state.ready && dependency) message = ui("中心缺少语音运行库，请在中心补齐依赖后重新准备模型。", "Install missing speech dependencies on the hub and prepare the model again.");
    else if (!state.ready && running) message = ui("中心正在准备语音模型。", "Hub preparing speech model.");
    else if (!state.ready && errors.length) message = ui("中心语音模型准备失败，请检查模型和可用空间后重试。", "Model setup failed. Check the model and storage, then retry.");
    else if (!state.asrReady) message = ui("中心转写模型尚未就绪。", "Hub transcription model not ready.");
    else if (!state.speakerReady) message = ui("转写可用，说话人区分尚未就绪。", "Transcription ready. Speaker detection pending.");
  }
  if (!message && !segments && !pending && !failures) message = ui("暂无可见转写，请检查中心识别状态。", "No visible transcripts. Check recognition on the hub.");
  return {
    backlog,
    message,
    refresh: running || (!!pending && !failures && !message),
    needsAttention: !!(pending || failures || message),
  };
}
