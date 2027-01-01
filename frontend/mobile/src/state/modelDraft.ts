export interface LlmFormState {
  provider: string;
  baseUrl: string;
  model: string;
  apiKey: string;
  consent: boolean;
}

export const INITIAL_LLM_FORM_STATE: LlmFormState = {
  provider: "openai",
  baseUrl: "",
  model: "",
  apiKey: "",
  consent: false,
};

export function editModelDraft(current: LlmFormState, change: Partial<LlmFormState>): LlmFormState {
  const next = { ...current, ...change };
  if (next.provider !== current.provider || next.baseUrl !== current.baseUrl) {
    return { ...next, apiKey: "", consent: false };
  }
  return next;
}
