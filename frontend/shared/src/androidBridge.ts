import type { AndroidBridgeLike, AndroidBridgeStateShape } from "./types.ts";

export type ContinuousRecordingState = "recording" | "paused" | "interrupted";

export interface AndroidBridgeBannerSummary {
  shouldShow: boolean;
  recordingState: ContinuousRecordingState | null;
  recordingClips: number;
  queuedCount: number;
  lowPower: boolean;
  batteryPct: number | null;
  tone: "ok" | "warn";
}

function toNonNegativeInt(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return Math.max(0, Math.floor(value));
}

export function parseAndroidBridgeState(
  raw: string | null | undefined,
): AndroidBridgeStateShape | null {
  if (!raw || typeof raw !== "string") return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    return parsed as AndroidBridgeStateShape;
  } catch {
    return null;
  }
}

export function normalizeRecordingState(raw: unknown): ContinuousRecordingState | null {
  if (raw === "recording" || raw === "paused" || raw === "interrupted") return raw;
  return null;
}

export function recordingStateLabelKey(state: ContinuousRecordingState): string {
  if (state === "recording") return "持续录音中";
  if (state === "paused") return "录音已暂停";
  return "录音已中断";
}

export function summarizeAndroidBridgeState(
  state: AndroidBridgeStateShape | null | undefined,
): AndroidBridgeBannerSummary {
  if (!state) {
    return {
      shouldShow: false,
      recordingState: null,
      recordingClips: 0,
      queuedCount: 0,
      lowPower: false,
      batteryPct: null,
      tone: "ok",
    };
  }

  const recordingState = normalizeRecordingState(state.recording_state);
  const recordingClips = toNonNegativeInt(state.recording_clips) ?? 0;
  const queuedCount =
    toNonNegativeInt(state.recording_queued) ??
    toNonNegativeInt(state.recording_queue_count) ??
    0;
  const lowPower = state.low_power === true;
  const batteryPct =
    typeof state.battery_pct === "number" && Number.isFinite(state.battery_pct)
      ? Math.max(0, Math.min(100, Math.round(state.battery_pct)))
      : null;

  const shouldShow = recordingState !== null || queuedCount > 0 || lowPower;
  const tone: "ok" | "warn" =
    queuedCount > 0 || lowPower || recordingState === "paused" || recordingState === "interrupted"
      ? "warn"
      : "ok";

  return {
    shouldShow,
    recordingState,
    recordingClips,
    queuedCount,
    lowPower,
    batteryPct,
    tone,
  };
}

export function readAndroidLocalConsoleToken(
  bridge: AndroidBridgeLike | undefined,
  options: { isLoopback: boolean; hasExistingToken: boolean; forceRefresh?: boolean },
): string {
  if (!options.isLoopback || !bridge) return "";
  if (!options.forceRefresh && options.hasExistingToken) return "";
  try {
    const raw = options.forceRefresh
      ? bridge.refreshLocalConsoleToken?.()
      : bridge.getLocalConsoleToken?.();
    return typeof raw === "string" ? raw.trim() : "";
  } catch {
    return "";
  }
}
