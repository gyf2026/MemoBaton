import type { AndroidBridgeWindowLike } from "./bridge/nativeBridge";

const win = window as AndroidBridgeWindowLike;
export const device = win.memobatonAndroid ?? win.memophinAndroid;
// Shared by the first frame, hub picker and recorder.
export const defaultBar = "#EAF1FB";
device?.setStatusBarColor?.(defaultBar);
const language = device?.getSystemLanguage?.() || navigator.language;
const chinese = /^zh(?:[-_]|$)/i.test(language);
document.documentElement.lang = chinese ? "zh-CN" : "en";
document.title = chinese ? "续记 · MemoBaton" : "MemoBaton";
