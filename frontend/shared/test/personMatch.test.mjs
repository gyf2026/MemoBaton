import assert from "node:assert/strict";
import test from "node:test";
import { matchKnownPeople, matchMemoryPeople, mergeKnownPeople } from "../src/personMatch.ts";

test("mergeKnownPeople combines notes and voiceprints by name or alias", () => {
  const merged = mergeKnownPeople(
    [
      { id: 1, name: "林雅", aliases: ["小雅"], note: "女儿" },
      { id: 2, name: "张敏", aliases: ["敏敏"], note: "妻子" },
      { id: 3, name: "王五", aliases: [], note: "同事" },
    ],
    [
      { id: "vp-1", label: "小雅" },
      { id: "vp-2", label: "我" },
    ],
  );
  assert.equal(merged.length, 4);
  const linya = merged.find((p) => p.name === "林雅");
  assert.equal(linya?.voiceprintId, "vp-1");
  assert.equal(linya?.personNoteId, 1);
  const me = merged.find((p) => p.name === "我");
  assert.equal(me?.voiceprintId, "vp-2");
  assert.equal(me?.personNoteId, undefined);
});

test("matchKnownPeople supports exact, alias, substring, CJK typo, and English typo", () => {
  const people = mergeKnownPeople(
    [
      { id: 1, name: "林雅", aliases: ["小雅"], note: "女儿" },
      { id: 2, name: "Alex", aliases: ["老王"], note: "PM" },
      { id: 3, name: "李四", aliases: [], note: "设计师" },
    ],
    [],
  );

  // Exact name
  const exact = matchKnownPeople("林雅", people);
  assert.equal(exact.exact?.name, "林雅");
  assert.equal(exact.fuzzy.length, 0);

  // Alias match
  const alias = matchKnownPeople("小雅", people);
  assert.equal(alias.exact, undefined);
  assert.equal(alias.fuzzy[0]?.name, "林雅");

  // Substring match
  const sub = matchKnownPeople("林", people);
  assert.equal(sub.fuzzy[0]?.name, "林雅");

  // CJK typo
  const cjkTypo = matchKnownPeople("林亚", people);
  assert.equal(cjkTypo.exact, undefined);
  assert.equal(cjkTypo.fuzzy[0]?.name, "林雅");

  // CJK reversed
  const cjkRev = matchKnownPeople("雅林", people);
  assert.equal(cjkRev.fuzzy[0]?.name, "林雅");

  // English typo (edit distance 2 on length 4? Wait: Alxe -> Alex is distance 2 on len 4, try Alek -> distance 1)
  const enTypo = matchKnownPeople("Alek", people);
  assert.equal(enTypo.fuzzy[0]?.name, "Alex");

  // Unmatched
  const none = matchKnownPeople("周杰伦", people);
  assert.equal(none.exact, undefined);
  assert.equal(none.fuzzy.length, 0);
});

test("matchMemoryPeople matches known people, aliases, parentheticals, and self accurately", () => {
  const people = mergeKnownPeople(
    [
      { id: 1, name: "林雅", aliases: ["小雅"], note: "女儿" },
      { id: 2, name: "我", aliases: ["陈明", "小明"], note: "本人" },
    ],
    [{ id: "vp-1", label: "我" }],
  );

  // Voice memory with self + generic speaker
  assert.deepEqual(
    matchMemoryPeople({ kind: "summary", details: { participants: ["我", "说话人 1"], people: [] } }, people),
    ["我"],
  );

  // Multi-speaker family memory with self placed first
  assert.deepEqual(
    matchMemoryPeople(
      {
        kind: "conversation",
        details: {
          participants: ["说话人 1", "我"],
          people: ["家人", "孩子", "妈妈", "我女儿", "林雅"],
        },
      },
      people,
    ),
    ["我", "林雅"],
  );

  // Alias resolution
  assert.deepEqual(
    matchMemoryPeople({ kind: "summary", details: { participants: ["小雅"], people: ["陈明"] } }, people),
    ["我", "林雅"],
  );

  // Parenthetical resolution
  assert.deepEqual(
    matchMemoryPeople({ kind: "summary", details: { people: ["女儿（林雅）"] } }, people),
    ["林雅"],
  );

  // Single-character self must not false-match "我女儿"
  assert.deepEqual(
    matchMemoryPeople({ kind: "summary", details: { participants: ["说话人 1"], people: ["我女儿"] } }, people),
    [],
  );

  // Segment speaker matching
  assert.deepEqual(
    matchMemoryPeople({ kind: "segment", speaker_label: "我" }, people),
    ["我"],
  );
  assert.deepEqual(
    matchMemoryPeople({ kind: "segment", speaker_label: "说话人 1" }, people),
    [],
  );

  // Empty knownPeople still resolves "我"
  assert.deepEqual(
    matchMemoryPeople({ kind: "summary", details: { participants: ["我", "说话人 1"] } }, []),
    ["我"],
  );
});
