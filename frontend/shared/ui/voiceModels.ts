import type { ResourceCatalogModel, ResourceJob } from "../../shared/src/types.ts";
import { ui } from "../../shared/src/ui.ts";
import { formatBytes } from "./domain.ts";

const asr = "asr.sensevoice-small-int8";
const speaker = "voiceprint.3dspeaker-campplus";
const names = new Map([
  [asr, "SenseVoice Small"],
  [speaker, "3D-Speaker CAM++"],
  ["voiceprint.pyannote-segmentation-3", "Pyannote 3.0"],
]);

function status(job?: ResourceJob, model?: ResourceCatalogModel) {
  switch (job?.status) {
    case "running": {
      const done = job.downloaded_bytes;
      const total = job.total_bytes;
      if (total > 0 && done >= total) return ui("校验中", "Verifying");
      const progress = done > 0 ? " · " + formatBytes(done) + (total > 0 ? " / " + formatBytes(total) : "") : "";
      return ui("下载中", "Downloading") + progress;
    }
    case "queued": return ui("排队中", "Queued");
    case "failed": return ui("准备失败", "Setup failed");
    case "succeeded": return ui("已就绪", "Ready");
    case "needs_config": return ui("待配置", "Setup required");
    case "skipped":
      // The server also skips downloads when recognition is disabled or paused.
      if (job.resource_id.endsWith(".local") || job.message?.includes("复用")) return ui("已复用本地模型", "Using local model");
      if (/停用|暂停/.test(job.message)) return ui("已停止", "Stopped");
      break;
  }
  if (model?.installed || model?.source_status === "installed") return ui("已安装", "Installed");
  if (model?.reusable || model?.source_status === "reusable_local") return ui("本地可用", "Available locally");
  if (model?.source_status === "downloadable") return ui("未下载", "Not downloaded");
  return ui("状态未知", "Unknown");
}

export function voiceModels(catalog: ResourceCatalogModel[] = [], jobs: ResourceJob[] = []) {
  const purposes = new Map([
    ["asr", ui("语音转写", "Transcription")],
    ["voiceprint", ui("声纹识别", "Voice matching")],
    ["segmentation", ui("说话人分离", "Speaker segmentation")],
  ]);
  const models = new Map(catalog.filter(m => purposes.has(m.kind)).map(m => [m.id, m]));
  const latest = new Map<string, ResourceJob>();
  for (const job of jobs) {
    if (job.feature !== "recording") continue;
    const resource = job.resource_id;
    const id = resource === "asr.local" ? asr : resource === "voiceprint.local" ? speaker : resource;
    const old = latest.get(id);
    // The registry returns newest first, including its tie-break for equal timestamps.
    if (!old || Date.parse(job.updated_at) > Date.parse(old.updated_at)) latest.set(id, job);
  }
  const ids = new Set([...names.keys(), ...models.keys(), ...latest.keys()]);
  return [...ids].filter(id => models.has(id) || latest.has(id)).map(id => {
    const model = models.get(id);
    const job = latest.get(id);
    const kind = model?.kind ?? (id.includes("segmentation") ? "segmentation" : id.split(".")[0]);
    return {
      id,
      purpose: purposes.get(kind) ?? ui("语音识别", "Speech recognition"),
      name: names.get(id) ?? (model?.name !== id ? model?.name : undefined) ?? ui("自定义模型", "Custom model"),
      status: status(job, model),
      active: job?.status === "queued" || job?.status === "running",
      failed: job?.status === "failed",
    };
  });
}
