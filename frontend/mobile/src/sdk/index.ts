import { ui } from "../../../shared/src/ui.ts";
export * from "../../../shared/src/index.ts";

import {
  StaleTargetResponseError,
  classifyPluginState,
  isAllowedTargetOrigin,
  resolveRequestUrl,
  type PluginEffectiveState,
  type PluginInfo,
} from "../../../shared/src/index.ts";

export type PluginVisualState = PluginEffectiveState;

export function getPluginVisualState(
  plugin: PluginInfo | undefined | null,
  options?: { lowPower?: boolean },
): PluginVisualState {
  if (!plugin) return "disabled";
  return classifyPluginState(plugin, options);
}

export function isAbortError(error: unknown): boolean {
  if (error instanceof StaleTargetResponseError) return true;
  if (!error || typeof error !== "object") return false;
  const err = error as { name?: string; code?: string };
  return err.name === "AbortError" || err.code === "ABORT_ERR" || err.code === "stale_target";
}

export function assertSameTargetOrigin(boundBaseUrl: string, candidatePathOrUrl: string): string {
  const allowed = isAllowedTargetOrigin(boundBaseUrl, candidatePathOrUrl);
  if (!allowed) {
    throw new Error(ui("cross_origin: 请求目标与当前绑定后端源不一致，已拒绝代理", "cross_origin: The request does not match the connected server’s origin."));
  }
  return resolveRequestUrl(boundBaseUrl, candidatePathOrUrl).url;
}

export function pairingError(reason?: string) {
  switch (reason?.replace(/^pairing_/, "")) {
    case "already_claimed":
    case "claimed": return ui("此链接已使用。已配对的设备可直接重新连接，其他设备请获取新链接。", "Link already used. Paired devices can reconnect. Other devices need a new link.");
    case "expired": return ui("此链接已过期，请获取新链接。", "Link expired. Get a new link.");
    case "cancelled": return ui("此链接已取消，请获取新链接。", "Link revoked. Get a new link.");
    case "instance_mismatch": return ui("链接对应的记忆中心已变化，请重新配对。", "The memory hub has changed. Pair again.");
    case "invalid":
    case "not_found": return ui("配对链接无效，请检查完整链接或获取新链接。", "Invalid pairing link. Check the full link or get a new one.");
    default: return undefined;
  }
}
