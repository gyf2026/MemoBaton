import type { RecordingSegment } from "../src/types.ts";

// Only exact neighbours or overlapping turns of the same anonymous speaker.
// Include hidden rows in the overlap check, never in a suggested sample.
export function voiceRuns(rows: RecordingSegment[], hidden: ReadonlySet<string>, audio: number, origin?: string | null, more = false) {
  const result = new Map<number, RecordingSegment>();
  const zero = Date.parse(origin ?? "");
  if (!Number.isFinite(zero)) return result;
  const timeline = rows.filter(r => r.audio_id === audio).map(row => ({
    row, start: Date.parse(row.started_at), end: Date.parse(row.ended_at),
  })).sort((a,b) => a.start - b.start);
  if (timeline.some(t => !(t.end > t.start))) return result;
  let i = 0, priorEnd = -Infinity;
  const eligible = (r: RecordingSegment) => r.has_audio && !r.speaker_confirmed && r.speaker !== "me" &&
      !hidden.has("clip:s:" + r.id) && /^说话人 [0-9]+$/.test(r.speaker_label ?? "");
  while (i < timeline.length) {
    const first = i++;
    const {row, start} = timeline[first];
    let end = timeline[first].end;
    if (eligible(row)) {
      while (i < timeline.length && timeline[i].start <= end &&
        eligible(timeline[i].row) && timeline[i].row.speaker_label === row.speaker_label &&
        timeline[i].row.source === row.source) {
        end = Math.max(end, timeline[i++].end);
      }
      if (start >= zero && start >= priorEnd && end - start > 8000 && (timeline[i] ? timeline[i].start >= end : !more)) {
        const sample = {...row, ended_at: new Date(end).toISOString()};
        for (let j = first; j < i; j++) result.set(timeline[j].row.id, sample);
      }
    }
    priorEnd = Math.max(priorEnd, end);
  }
  return result;
}
