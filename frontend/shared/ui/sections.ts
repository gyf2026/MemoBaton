import { ui } from "../src/ui.ts";

export const sections = {
  today: [ui("今天", "Today"), "house"],
  tasks: [ui("待办与日程", "Agenda"), "calendar-days"],
  library: [ui("AI 交互汇总", "AI conversations"), "messages-square"],
  audio: [ui("语音整理", "Voice summaries"), "audio-lines"],
  watch: [ui("值得留意", "Highlights"), "sparkles"],
  time: [ui("我的时间线", "Timeline"), "history"],
  people: [ui("人物", "People"), "users"],
  manage: [ui("功能管理", "Features"), "blocks"],
  devices: [ui("已连接设备", "Devices"), "monitor-smartphone"],
  network: [ui("网络管理", "Network"), "server"],
  system: [ui("系统设置", "System settings"), "settings-2"],
} as const;
export type Section = keyof typeof sections;
export const contents: Section[] = ["today", "tasks", "library", "audio", "watch", "time", "people"];
export const sectionFor = (page: string) =>
  (Object.keys(sections) as Section[]).find((k) => sections[k][0] === page);
