import { ui } from "./ui.ts";
import type { MemoryItem, PluginInfo, TodoSuggestion } from "./types.ts";

function usable(plugin?: PluginInfo) {
  if (
    !plugin?.enabled ||
    !plugin.installed ||
    plugin.last_error ||
    plugin.low_power_paused ||
    plugin.restart_required
  )
    return false;
  const state = plugin.effective_state || plugin.state;
  if (state && !["running", "ready", "standby"].includes(state)) return false;
  return !plugin.model_state || plugin.model_state === "ready";
}

/** Read the desired switch separately from model availability and execution. */
export function speechRecognitionState(components?: Record<string, PluginInfo> | null, lowPower = false) {
  const transcription = components?.transcription;
  const speaker = components?.voiceprint;
  const enabled = !!transcription?.enabled;
  const paused =
    enabled &&
    !!(lowPower || transcription?.low_power_paused || transcription?.effective_state === "low_power_paused");
  const asrReady = enabled && !paused && usable(transcription);
  const speakerReady = enabled && !paused && usable(speaker);
  return { enabled, paused, asrReady, speakerReady, ready: asrReady && speakerReady };
}

export function recordingOffset(startedAt: string, audioStartedAt?: string | null) {
  if (!audioStartedAt) return null;
  const offset = (Date.parse(startedAt) - Date.parse(audioStartedAt)) / 1000;
  return Number.isFinite(offset) ? Math.max(0, offset) : null;
}

export function suggestionEvidence(item: TodoSuggestion): MemoryItem {
  return {
    id: "s:" + item.segment_id,
    kind: "segment",
    source: item.source,
    source_kind: "voice",
    time: "",
    text: item.quote,
    speaker_label: item.speaker_label ?? undefined,
    speaker_confirmed: item.speaker_confirmed,
    audio_id: item.audio_id ?? undefined,
    has_audio: item.has_audio,
  };
}

/** Unified owner check: legacy `admin` tokens are treated identically to `owner`. */
export function isOwnerScopes(scopes?: readonly string[] | null): boolean {
  return Array.isArray(scopes) && (scopes.includes("owner") || scopes.includes("admin"));
}

export function canCorrectSpeech(scopes: readonly string[]) {
  return isOwnerScopes(scopes);
}

export function speechReviewNotice(item: MemoryItem) {
  if (item.needs_refresh || item.details?.transcript_changed === true)
    return ui("转写或说话人已更正，旧推断已失效。请核对保留的人工内容和已确认待办。", "Transcript or speaker corrected. Previous suggestions are outdated. Review manual edits and confirmed tasks.");
  if (item.details?.inferences_invalidated === true)
    return ui("整理内容已校对，旧推断已失效。人工内容和已确认待办仍保留。", "Summary corrected. Previous suggestions are outdated. Manual edits and confirmed tasks are kept.");
  return "";
}

export function canPlaySpeech(scopes: readonly string[]) {
  return isOwnerScopes(scopes);
}
