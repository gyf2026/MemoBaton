import { ui, english } from "../../../shared/src/ui.ts";
import type { BackendTarget, BackendTargetStatus, MemoryItem } from "../sdk/index.ts";
import type { MicPermissionState } from "../bridge/nativeBridge.ts";

// Use the same saved order in the center picker and recording queue, even
// when the selected target is a snapshot copy or two grants share an address.
export function pairingSuffix(targets: BackendTarget[], id: string): string {
  const paired = targets.filter(t => t.mode === "remote" && t.baseUrl);
  const index = paired.findIndex(t => t.id === id);
  return index < 0 || paired.length < 2 ? "" : (english ? ` · Pairing ${index + 1}` : ` · 配对 ${index + 1}`);
}

export function targetStatusLabel(status: BackendTargetStatus): string {
  switch (status) {
    case "online":
      return ui("在线", "Online");
    case "connecting":
      return ui("连接中", "Connecting");
    case "unauthorized":
      return ui("未授权", "Unauthorized");
    case "offline":
      return ui("离线", "Offline");
    default:
      return ui("未连接", "Disconnected");
  }
}

export function pluginInstallStateLabel(state: string): string {
  switch (state) {
    case "not_installed":
      return ui("未安装", "Not installed");
    case "installed":
      return ui("已安装", "Installed");
    case "ready":
      return ui("就绪", "Ready");
    case "running":
      return ui("运行中", "Running");
    case "paused":
      return ui("已暂停", "Paused");
    case "needs_permission":
      return ui("需授权", "Permission needed");
    case "missing_dependency":
      return ui("缺少依赖", "Missing dependencies");
    case "error":
      return ui("错误", "Error");
    default:
      return state;
  }
}

export function formatDuration(totalSeconds: number): string {
  const safe = Math.max(0, Math.floor(totalSeconds));
  const hrs = Math.floor(safe / 3600);
  const mins = Math.floor((safe % 3600) / 60);
  const secs = safe % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return hrs > 0 ? `${pad(hrs)}:${pad(mins)}:${pad(secs)}` : `${pad(mins)}:${pad(secs)}`;
}

export function isSegmentItem(item: MemoryItem): boolean {
  return item.kind === "segment";
}

export function formatMemoryKindLabel(kind: string | undefined): string {
  switch (kind) {
    case "segment":
      return ui("转写片段", "Transcript segment");
    case "summary":
      return ui("总结", "Summary");
    case "conversation":
      return ui("对话", "Conversation");
    case "observation":
      return ui("观察", "Observation");
    case "activity":
      return ui("活动", "Activity");
    case "profile":
      return ui("画像", "Profile");
    default:
      return kind || ui("记忆", "Memory");
  }
}

export interface MicPermissionBanner {
  title: string;
  message: string;
  actionLabel: string;
}

/**
 * Only show the permission-missing warning when native permission is explicitly
 * `denied` or `prompt`. Pre-refresh / unavailable (`unknown`) states must never
 * display a false "需要麦克风权限" banner.
 */
export function describeMicPermissionBanner(
  permission: MicPermissionState,
): MicPermissionBanner | null {
  if (permission === "granted" || permission === "unknown") {
    return null;
  }
  if (permission === "denied") {
    return {
      title: ui("需要麦克风权限", "Microphone permission needed"),
      message: ui("当前状态：已拒绝。开启权限后即可开始录音。", "Access denied. Allow microphone access to record."),
      actionLabel: ui("授权麦克风", "Allow microphone"),
    };
  }
  return {
    title: ui("需要麦克风权限", "Microphone permission needed"),
    message: ui("当前状态：尚未授权。开启权限后即可开始录音。", "Allow microphone access to start recording."),
    actionLabel: ui("授权麦克风", "Allow microphone"),
  };
}
