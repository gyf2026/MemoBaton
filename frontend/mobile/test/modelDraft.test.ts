import assert from "node:assert/strict";
import { test } from "node:test";
import { editModelDraft, INITIAL_LLM_FORM_STATE } from "../src/state/modelDraft.ts";

test("provider and URL edits clear the draft credential and consent together", () => {
  const draft = { ...INITIAL_LLM_FORM_STATE, apiKey: "synthetic", consent: true, baseUrl: "https://one.invalid" };
  for (const change of [{ provider: "ollama" }, { baseUrl: "https://two.invalid" }, { baseUrl: "" }]) {
    const next = editModelDraft(draft, change);
    assert.equal(next.apiKey, "");
    assert.equal(next.consent, false);
  }
  assert.deepEqual(editModelDraft(draft, { model: "model-2" }), { ...draft, model: "model-2" });
});
