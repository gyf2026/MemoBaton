import test from "node:test";
import assert from "node:assert/strict";
import { voiceRuns } from "../ui/voiceRuns.ts";

const iso = ms => new Date(ms).toISOString();
const row = (id,start,end,extra={}) => ({
  id, audio_id: 1, source:"mic", started_at:iso(start), ended_at:iso(end),
  speaker_label:"说话人 1", has_audio:true, ...extra,
});
const runs = (...rows) => voiceRuns(rows,new Set(),1,iso(0));

test("strict eight-second boundary and real continuous interval", () => {
  assert.equal(runs(row(1,0,8000)).size,0);
  assert.equal(runs(row(1,0,8001)).size,1);
  const sample = runs(row(2,5000,18000),row(1,500,5000));
  assert.equal(sample.size,2);
  assert.equal(sample.get(2).started_at,iso(500));
  assert.equal(sample.get(1).ended_at,iso(18000));
  assert.equal(runs(row(1,0,5000),row(2,4000,8000)).size,0);
  assert.equal(runs(row(1,0,5000),row(2,5001,9000)).size,0);
});

test("speaker, source, recording, visibility and overlapping speech boundaries", () => {
  for (const extra of [{audio_id:2},{source:"other"},{speaker_label:"说话人 2"},
    {speaker_label:"我"},{speaker_confirmed:true},{speaker:"me"},{has_audio:false}]) {
    assert.equal(runs(row(1,0,5000),row(2,5000,9100,extra)).size,0);
  }
  assert.equal(runs(row(1,0,10000),row(2,100,500,{speaker_label:"B"})).size,0);
  assert.equal(voiceRuns([row(1,0,5000),row(2,5000,9000)],new Set(["clip:s:2"]),1,iso(0)).size,0);
});
