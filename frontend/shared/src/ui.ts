// The mobile entry sets the document language before importing shared views.
// Desktop and non-browser SDK callers retain their existing Chinese copy.
export const english = typeof document !== "undefined" && document.documentElement.lang === "en";

export const language = english ? "en" : "zh";

export function ui(zh: string, en: string) {
  return english ? en : zh;
}
