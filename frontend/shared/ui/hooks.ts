import type { Session } from "./session";
import { Snapshots } from "./snapshots.ts";

import { ui } from "../../shared/src/ui.ts";
import { useCallback, useEffect, useMemo, useState, useSyncExternalStore, useRef } from "react";
import { ApiError } from "@memobaton/shared";
export function errorText(e: unknown) {
  if (e instanceof ApiError) {
    if (e.status === 0 && (e.code === "network_error" || e.code === "no_target_configured"))
      return ui("未连接到后端", "Not connected to the backend");
    if (e.code === "request_timeout" || e.status === 504)
      return ui("后端响应超时，请稍后刷新查看结果", "Request timed out. Refresh later to check the result.");
    if (e.code === "backup_failed") return ui("未创建备份，请检查录音文件是否完整、目录权限和可用空间。", "Backup failed. Check recording files, folder permissions and free space.");
    if (e.code === "instance_mismatch") return ui("实例已变化，请切换后端重新验证", "Server changed. Switch servers to verify again.");
    if (e.code === "agent_access_disabled") return ui("请到「Agent 管理」开启「允许 Agent 接入」。", "Turn on Allow agent access in Manage agents.");
    if (e.status === 401 || e.status === 403)
      return ui("身份失效或权限不足，请检查当前后端与授权", "Session expired or insufficient access. Check the server and permissions.");
    if (e.status === 409) return ui("记录已变化，请刷新后重试", "Record changed. Refresh and try again.");
    return ui("请求失败 · ", "Request failed · ") + (e.code || e.status);
  }
  return ui("无法完成请求，请检查后端、输入和访问范围", "Request failed. Check server, input and permissions.");
}
export function useRead<T>(
  load: (signal: AbortSignal) => Promise<T>,
  id = "",
  // A predicate also retains the last same-scope result on matching errors.
  keepDuringReload: boolean | ((error: unknown) => boolean) = false,
) {
  const [result, set] = useState<{ data?: T; error?: string; id: string; version?: number; transient?: boolean }>({
    id,
  });
  const [v, bump] = useState(0);
  useEffect(() => {
    const ctl = new AbortController();
    set(previous => keepDuringReload && previous.id === id && !previous.error ? previous : { id });
    load(ctl.signal).then(
      (data) => {
        if (!ctl.signal.aborted) set({ id, data, version: v });
      },
      (err) => {
        if (ctl.signal.aborted) return;
        if (typeof keepDuringReload === "function" && keepDuringReload(err)) {
          set(previous => ({ id, version: v, transient: true, data: previous.id === id ? previous.data : undefined }));
        } else set({ id, version: v, error: errorText(err) });
      },
    );
    return () => ctl.abort();
  }, [id, v, keepDuringReload]);
  return {
    ...(result.id === id ? result : {}),
    pending: result.id !== id || result.version !== v,
    reload: () => bump((i) => i + 1),
  };
}
export function useAction() {
  const [message, set] = useState(""),
    [busy, setBusy] = useState(false);
  const lock = useRef(false);
  async function run(fn: () => Promise<string | void>) {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    set("");
    try {
      set((await fn()) || "");
    } catch (e) {
      set(errorText(e));
    } finally {
      setBusy(false);
      lock.current = false;
    }
  }
  return { message, run, busy, clear: () => set("") };
}

// Only small presentation choices live for the lifetime of a remote view.
export function useTabState<T>(s: Session, key: string, initial: T) {
  const state = useState<T>(() => s.remoteSnapshots && s.tabState.has(key) ? s.tabState.get(key) as T : initial);
  useEffect(() => {
    if (s.remoteSnapshots) s.tabState.set(key, state[0]);
  }, [s, key, state[0]]);
  return state;
}

// A null session keeps results local to this mount (details, searches, local hosts).
export function useSnapshot<T>(
  session: Session | null,
  name: string,
  load: (signal: AbortSignal, previous?: T) => Promise<T>,
  visit = "",
) {
  const local = useMemo(() => new Snapshots(), [name, visit, session]);
  return useStoredSnapshot(session?.remoteSnapshots ?? local, name, load, visit);
}

export function useStoredSnapshot<T>(
  store: Snapshots,
  key: string,
  load: (signal: AbortSignal, previous?: T) => Promise<T>,
  visit = "",
) {
  const loader = useRef(load);
  loader.current = load;
  const subscribe = useCallback((notify: () => void) =>
    store.subscribe<T>(key, notify, (signal, previous) => loader.current(signal, previous)),
    [store, key, visit]);
  const result = useSyncExternalStore(subscribe, () => store.get<T>(key));
  return {
    ...result,
    error: result.error ? errorText(result.error) : undefined,
    reload: () => store.read(key, true),
    append: (next: (signal: AbortSignal, previous?: T) => Promise<T>) => store.read(key, true, next),
  };
}

// Store a single coherent prefix. Replaying its depth on revalidation avoids
// stitching new first pages to obsolete offsets or per-project cursors.
export function usePagePrefix<T, M = undefined>(
  session: Session | null, key: string,
  fetch: (signal: AbortSignal, cursor?: string) => Promise<{ items: T[]; next?: string | null; meta?: M }>,
) {
  type Prefix = { meta?: M; items: T[]; depth: number; next?: string | null };
  async function extend(signal: AbortSignal, prefix?: Prefix): Promise<Prefix> {
    const cursor = prefix?.next ?? undefined;
    const page = await fetch(signal, cursor);
    return {
      meta: prefix ? prefix.meta : page.meta,
      depth: (prefix?.depth ?? 0) + 1,
      items: prefix ? prefix.items.concat(page.items) : page.items,
      next: page.next !== cursor ? page.next : undefined,
    };
  }
  const result = useSnapshot<Prefix>(session, key, async (signal, previous) => {
    let prefix = await extend(signal);
    while (prefix.next && prefix.depth < (previous?.depth ?? 1)) {
      signal.throwIfAborted();
      prefix = await extend(signal, prefix);
    }
    return prefix;
  });
  return { ...result, more: () => result.append(extend) };
}

// listTokens returns source labels and grant metadata, never bearer credentials.
export function useSourceLabels(s: Session, visit = "") {
  return useSnapshot(s, "sourceLabels", async signal =>
    s.canListTokens ? (await s.client.listTokens(signal)).tokens : [], visit);
}
