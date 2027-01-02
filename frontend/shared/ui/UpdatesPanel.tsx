import { useEffect, useState } from "react";
import type { UpdateStatusResponse } from "@memobaton/shared";
import { ui } from "../src/ui.ts";
import type { Session } from "./session";
import { useAction, useRead } from "./hooks";

declare const __WEB_BUILD__: string | undefined;

interface LocalAppUpdateState {
  status: string;
  current_version: string;
  current_version_code: number;
  available_version?: string;
  size_bytes?: number;
  download_bytes?: number;
  waiting_recording_stop?: boolean;
  configured?: boolean;
  error?: string;
}

interface MobileAppBridge {
  getState(): LocalAppUpdateState;
  check(): void;
  install(): void;
}

function formatBytes(bytes?: number | null): string {
  if (!bytes || bytes <= 0) return "";
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function readLoadedBuild(): string {
  return typeof __WEB_BUILD__ !== "undefined" && __WEB_BUILD__ ? __WEB_BUILD__ : "dev";
}

function readAppUpdatesBridge(s: Session): MobileAppBridge | undefined {
  const maybe = s as Session & { device?: { appUpdates?: MobileAppBridge } };
  return maybe.device?.appUpdates;
}

export function UpdatesPanel({ s }: { s: Session }) {
  const appBridge = readAppUpdatesBridge(s);
  const isAndroidStandalone = !!appBridge && s.target.mode === "local";
  const isAndroidRemote = !!appBridge && s.target.mode === "remote";

  const status = useRead<UpdateStatusResponse>(
    (a) => s.client.getUpdateStatus(a),
    String(s.viewId),
    !isAndroidStandalone,
  );
  const action = useAction();
  const [checkError, setCheckError] = useState<string>("");
  const [justInstalledBuild, setJustInstalledBuild] = useState<string | null>(null);
  const [localApp, setLocalApp] = useState<LocalAppUpdateState | null>(() => {
    try {
      return appBridge ? appBridge.getState() : null;
    } catch {
      return null;
    }
  });

  useEffect(() => {
    if (!appBridge) return;
    const sync = () => {
      try {
        setLocalApp(appBridge.getState());
      } catch {
        // Ignore bridge read errors during teardown.
      }
    };
    window.addEventListener("memobaton:native-state", sync);
    return () => window.removeEventListener("memobaton:native-state", sync);
  }, [appBridge]);

  const data = status.data;

  // Poll lightly only while an async desktop install is actively in progress.
  const activeJob =
    data?.status === "downloading" ||
    data?.status === "restarting" ||
    data?.status === "waiting_recording_stop";
  useEffect(() => {
    if (!activeJob || isAndroidStandalone) return;
    const timer = window.setInterval(() => status.reload(), 2000);
    return () => window.clearInterval(timer);
  }, [activeJob, isAndroidStandalone, status.reload]);

  const loadedBuild = readLoadedBuild();
  const activeHubBuild = s.mobile ? data?.mobile_build : data?.web_build;
  const pageBehindHub =
    !appBridge &&
    ((loadedBuild !== "dev" &&
      !!activeHubBuild &&
      activeHubBuild !== "dev" &&
      activeHubBuild !== loadedBuild) ||
      (!!justInstalledBuild && justInstalledBuild !== loadedBuild));

  const isOwner = s.scopes.includes("owner");
  const currentUiTarget: "web" | "mobile" = s.mobile ? "mobile" : "web";
  const primaryCandidate =
    data?.available?.find((item) => item.target === "desktop") ??
    data?.available?.find((item) => item.target === currentUiTarget) ??
    data?.available?.[0];
  const hostManual =
    data?.host_update_available && !data.host_update_available.can_install
      ? data.host_update_available
      : null;

  async function onCheckHub() {
    setCheckError("");
    try {
      const next = await s.client.checkUpdates();
      status.reload();
      return next.available.length || next.host_update_available
        ? ui("发现可用更新", "Update available")
        : ui("已是最新版本", "Up to date");
    } catch (err) {
      const msg = err instanceof Error ? err.message : ui("检查更新失败", "Update check failed");
      setCheckError(msg);
      throw err;
    }
  }

  async function onInstallHub(target: "web" | "mobile" | "desktop") {
    const res = await s.client.installUpdate(target);
    const isCurrentUi = target === currentUiTarget;
    if (res.status === "ready_to_reload" && isCurrentUi) {
      setJustInstalledBuild(res.build || "updated");
    }
    status.reload();
    if (res.status === "ready_to_reload") {
      if (!isCurrentUi) {
        return target === "mobile"
          ? ui("移动网页已更新，手机端刷新后生效", "Mobile web updated — reload on mobile to apply")
          : ui("桌面网页已更新，电脑端刷新后生效", "Desktop web updated — reload on desktop to apply");
      }
      return ui("已安装新网页，刷新后生效", "New web version ready — reload to apply");
    }
    if (res.status === "downloading") {
      return ui("已开始下载更新包…", "Downloading update package…");
    }
    if (res.status === "waiting_recording_stop") {
      return ui("已下载，将在停录后自动安装", "Downloaded — will install after recording stops");
    }
    return ui("正在安装并重启…", "Installing and restarting…");
  }

  function onReload() {
    if (s.drafts.size > 0) {
      if (!confirm(ui("当前有未保存的编辑内容，确定刷新页面吗？", "You have unsaved changes. Reload now?"))) {
        return;
      }
    }
    window.location.reload();
  }

  function renderLocalAppRow(labelText: string) {
    if (!localApp || !appBridge) return null;
    const isBusy = localApp.status === "checking" || localApp.status === "downloading";
    return (
      <article className="split">
        <div>
          <b>{labelText} · v{localApp.current_version}</b>
          <small>
            {localApp.status === "available" && localApp.available_version
              ? ui(
                  `发现新版 v${localApp.available_version}${localApp.download_bytes ? ` · ${formatBytes(localApp.download_bytes)}` : ""} · 覆盖安装`,
                  `v${localApp.available_version} available${localApp.download_bytes ? ` · ${formatBytes(localApp.download_bytes)}` : ""} · Install & restart`,
                )
              : localApp.status === "checking"
                ? ui("正在检查更新…", "Checking for updates…")
                : localApp.status === "downloading"
                  ? ui("正在下载安装包…", "Downloading package…")
                  : localApp.status === "awaiting_install_permission"
                    ? ui("请在系统设置允许安装未知应用，返回后将自动继续", "Allow app installs in system settings to continue automatically")
                    : localApp.status === "waiting_recording_stop"
                      ? ui("已下载，等待停录后安装", "Downloaded — waiting for recording to stop")
                      : localApp.status === "ready_to_install"
                        ? ui("安装包已就绪，请在系统弹窗确认安装", "Installer ready — confirm in system prompt")
                        : localApp.status === "up_to_date"
                          ? ui("已是最新版本", "Up to date")
                          : localApp.status === "error"
                            ? (localApp.error || ui("检查失败，请重试", "Check failed — retry"))
                            : ui("保留本机数据覆盖升级", "Data-preserving upgrade")}
          </small>
        </div>
        {localApp.status === "available" ? (
          <button className="primary" disabled={isBusy} onClick={() => appBridge.install()}>
            {isAndroidRemote ? ui("更新本机应用", "Update app") : ui("立即更新", "Update now")}
          </button>
        ) : (
          <button disabled={isBusy} onClick={() => appBridge.check()}>
            {localApp.status === "error" ? ui("重试", "Retry") : ui("检查更新", "Check for updates")}
          </button>
        )}
      </article>
    );
  }

  const summaryVersion = isAndroidStandalone && localApp
    ? `v${localApp.current_version}`
    : data?.release_version
      ? `v${data.release_version}`
      : status.pending
        ? "…"
        : "";
  const hasUpdateBadge =
    pageBehindHub ||
    Boolean(primaryCandidate) ||
    Boolean(localApp && localApp.status === "available");

  return (
    <details className="systemDetail" open={hasUpdateBadge || Boolean(action.message)}>
      <summary>
        {ui("版本与更新", "Version & updates")}
        <small>
          {summaryVersion}
          {pageBehindHub ? ui(" · 可刷新", " · Reload ready") : ""}
          {!pageBehindHub && isAndroidStandalone && localApp?.status === "available" && localApp.available_version
            ? ui(` · 新版 v${localApp.available_version}`, ` · v${localApp.available_version}`)
            : ""}
          {!pageBehindHub && !isAndroidStandalone && primaryCandidate
            ? ui(` · 新版 v${primaryCandidate.version}`, ` · v${primaryCandidate.version}`)
            : ""}
        </small>
      </summary>

      {isAndroidStandalone && renderLocalAppRow("MemoBaton")}
      {isAndroidRemote && renderLocalAppRow(ui("本机应用", "This app"))}

      {!isAndroidStandalone && (
        <article className="split">
          <div>
            <b>
              {isAndroidRemote ? ui("当前中心", "Connected hub") : "MemoBaton"}
              {data?.release_version ? ` · v${data.release_version}` : ""}
            </b>
            {data?.web_build && !s.mobile && (
              <small>{ui("网页构建：", "Web build: ")}{data.web_build}</small>
            )}
            {data?.mobile_build && s.mobile && (
              <small>{ui("移动网页构建：", "Mobile build: ")}{data.mobile_build}</small>
            )}
            {pageBehindHub && (
              <small>{ui("服务端已有新网页，刷新即可使用（不影响录音与后台服务）。", "New web version is active on this hub — reload to apply.")}</small>
            )}
            {!pageBehindHub && checkError && (
              <small role="alert">{checkError}</small>
            )}
            {!pageBehindHub && !checkError && data?.status === "downloading" && (
              <small>{ui("正在下载更新包，请稍候…", "Downloading update package…")}</small>
            )}
            {!pageBehindHub && !checkError && data?.status === "waiting_recording_stop" && (
              <small>{ui("更新包已下载，将在停录后自动安装。", "Downloaded — will install after recording stops.")}</small>
            )}
            {!pageBehindHub && !checkError && data?.status === "restarting" && (
              <small>{ui("正在安装并重启，请稍候…", "Installing and restarting…")}</small>
            )}
            {!pageBehindHub && !checkError && !activeJob && primaryCandidate && (
              <small>
                {primaryCandidate.target === "desktop"
                  ? ui(
                      `发现新版 v${primaryCandidate.version}${primaryCandidate.download_bytes ? ` · ${formatBytes(primaryCandidate.download_bytes)}` : ""} · 安装后重启`,
                      `v${primaryCandidate.version} available${primaryCandidate.download_bytes ? ` · ${formatBytes(primaryCandidate.download_bytes)}` : ""} · Restart required`,
                    )
                  : ui(
                      `发现${primaryCandidate.target === "mobile" ? "移动" : "桌面"}网页更新${primaryCandidate.download_bytes ? ` · ${formatBytes(primaryCandidate.download_bytes)}` : ""} · 无需重启`,
                      `${primaryCandidate.target} web update${primaryCandidate.download_bytes ? ` · ${formatBytes(primaryCandidate.download_bytes)}` : ""} · No restart`,
                    )}
              </small>
            )}
            {!pageBehindHub && !checkError && !activeJob && !primaryCandidate && hostManual && (
              <small>
                {ui(
                  `中心有新版 v${hostManual.version}（${hostManual.mode === "docker" ? "Docker 请拉取重建" : "请通过原安装脚本升级"}，数据卷保留）`,
                  `Hub v${hostManual.version} available (${hostManual.mode === "docker" ? "rebuild via Docker Compose" : "update with your installer script"}; data preserved)`,
                )}
              </small>
            )}
            {!pageBehindHub && !checkError && !activeJob && !primaryCandidate && !hostManual && data?.checked_at && (
              <small>{ui("已是最新版本", "Up to date")}</small>
            )}
            {status.data && !status.data.capabilities.configured && (
              <small>{ui("当前构建未配置更新验签公钥，手动检查将提示未配置。", "Update signing key not configured on this build.")}</small>
            )}
          </div>
          <div className="row">
            {pageBehindHub ? (
              <button className="primary" onClick={onReload}>
                {ui("刷新使用", "Reload to apply")}
              </button>
            ) : primaryCandidate && primaryCandidate.can_install && isOwner && !activeJob ? (
              <button
                className="primary"
                disabled={action.busy}
                onClick={() => action.run(() => onInstallHub(primaryCandidate.target as "web" | "mobile" | "desktop"))}
              >
                {isAndroidRemote ? ui("更新中心", "Update hub") : ui("立即更新", "Update now")}
              </button>
            ) : isOwner && !activeJob ? (
              <button disabled={action.busy} onClick={() => action.run(onCheckHub)}>
                {checkError ? ui("重试", "Retry") : ui("检查更新", "Check for updates")}
              </button>
            ) : null}
          </div>
        </article>
      )}
      {action.message && <output aria-live="polite">{action.message}</output>}
    </details>
  );
}
