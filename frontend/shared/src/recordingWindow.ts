import { ApiError, type RecordingAudioResult } from "./types.ts";
import type { RequestAdapterResponse } from "./adapters.ts";

// Matches the Android proxy's binary limit. Never concatenate the whole recording.
export const audioLimit = 512 * 1024;
const probeSize = 4096;

function mismatch(): never {
  throw new ApiError(502, { code: "recording_mismatch" });
}

export async function boundedAudio(resp: RequestAdapterResponse, signals: AbortSignal[]) {
  const tooLarge = () => new ApiError(413, { code: "recording_too_large" });
  if (Number(resp.headers.get("content-length")) > audioLimit) {
    void resp.body?.cancel().catch(() => {});
    throw tooLarge();
  }
  // The native adapter already enforces the limit before crossing the bridge.
  if (!resp.body) {
    const blob = await resp.blob();
    if (blob.size > audioLimit) throw tooLarge();
    return blob.arrayBuffer();
  }
  const reader = resp.body.getReader();
  const cancel = () => void reader.cancel().catch(() => {});
  const bytes = new Uint8Array(audioLimit);
  let used = 0;
  signals.forEach((s) => s.addEventListener("abort", cancel));
  try {
    while (!signals.some((s) => s.aborted)) {
      const { done, value } = await reader.read();
      if (done) return bytes.buffer.slice(0, used);
      if (used + value.length > audioLimit) throw tooLarge();
      bytes.set(value, used);
      used += value.length;
    }
    throw new DOMException("Aborted", "AbortError");
  } finally {
    cancel();
    signals.forEach((s) => s.removeEventListener("abort", cancel));
  }
}

export function rangeTotal(part: RecordingAudioResult, start: number, length: number) {
  const match = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(part.contentRange ?? "");
  const end = start + part.data.byteLength;
  const total = Number(match?.[3]);
  if (
    !match ||
    part.status !== 206 ||
    !part.data.byteLength ||
    Number(match[1]) !== start ||
    Number(match[2]) !== end - 1 ||
    !Number.isSafeInteger(total) ||
    end !== Math.min(start + length, total)
  )
    mismatch();
  return total;
}

export type AudioWindow = { blob: Blob; start: number; end: number; duration: number };

// PCM WAV only for partial playback. Keep RIFF metadata and cut on sample boundaries.
export async function readWindow(
  read: (range: string) => Promise<RecordingAudioResult>,
  cue: number,
  previous?: AudioWindow,
  until?: number,
): Promise<AudioWindow> {
  if (!Number.isFinite(cue) || cue < 0) mismatch();
  // Recheck access even when seeking inside a buffered window.
  const probe = await read(`bytes=0-${probeSize - 1}`);
  const total = probe.status === 200 ? probe.data.byteLength : rangeTotal(probe, 0, probeSize);
  // A bounded voice sample must never fall back to the entire response.
  if (until !== undefined && (!Number.isFinite(until) || until <= cue || total === probe.data.byteLength)) mismatch();
  if (total === probe.data.byteLength) {
    return {
      blob: new Blob([probe.data], { type: probe.contentType }),
      start: 0,
      end: Infinity,
      duration: Infinity,
    };
  }
  const view = new DataView(probe.data);
  const word = (at: number) => view.getUint32(at, true);
  if (view.getUint32(0) !== 0x52494646 || view.getUint32(8) !== 0x57415645 || word(4) + 8 !== total)
    mismatch();
  let rate = 0,
    align = 0;
  for (let i = 12; i + 8 <= view.byteLength;) {
    const tag = view.getUint32(i);
    const size = word(i + 4);
    const offset = i + 8;
    if (tag === 0x666d7420) {
      if (size < 16 || offset + 16 > view.byteLength || view.getUint16(offset, true) !== 1) mismatch();
      align = view.getUint16(offset + 12, true);
      rate = word(offset + 8);
      if (!align || !rate || rate !== word(offset + 4) * align) mismatch();
    }
    if (tag === 0x64617461) {
      if (!rate || offset + size > total || size % align || cue >= size / rate) mismatch();
      const duration = size / rate;
      if (until === undefined && previous?.duration === duration && cue >= previous.start && cue < previous.end) return previous;
      const start = Math.min(size - align, Math.round((cue * rate) / align) * align);
      const end = until === undefined ? size : Math.min(size, Math.floor(until * rate / align) * align);
      const length = Math.min(end - start, Math.floor((audioLimit - offset) / align) * align);
      if (length <= 0) mismatch();
      const chunk = await read(`bytes=${offset + start}-${offset + start + length - 1}`);
      if (rangeTotal(chunk, offset + start, length) !== total || chunk.data.byteLength !== length) mismatch();
      view.setUint32(4, offset + length - 8, true);
      view.setUint32(offset - 4, length, true);
      const blob = new Blob([probe.data.slice(0, offset), chunk.data], { type: "audio/wav" });
      return { blob, start: start / rate, end: (start + length) / rate, duration };
    }
    i = offset + size + (size % 2);
  }
  return mismatch();
}
