import { DisplayError } from "./displayError.ts";
import { ui } from "../../shared/src/ui.ts";
import { RuleUpdates } from "../../shared/ui/RuleUpdates";
import { device } from "./locale";
import { RecorderIndicator, useRecorderUpdates } from "./voice/RecorderIndicator";
import { BackgroundGuide } from "./BackgroundGuide";
import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { PairingWarning } from "../../shared/ui/PairingOptions";
import { pairingSuffix } from "./components/statusHelpers";
import { createNativeBridge } from "./bridge/nativeBridge";
import { MobileAppController } from "./state/appController";
import { rememberPair, apiBase, localHubLabel, createSession, pairing, permissions, type MobileSession } from "./session";
import { acceptsClientPairing, backendAddressKind, pairingError, ApiError, matchesPreview, parseCenterInviteLink, type PairingPreviewResult } from "./sdk";
import { HubName, useHubName } from "../../shared/ui/HubName";
import { savedHubName } from "../../shared/ui/session";
import { Icon } from "../../shared/ui/Visual";
import { errorText } from "../../shared/ui/hooks";
const Workspace = lazy(() => import("./Workspace"));
const bridge = createNativeBridge();
const controller = bridge ? new MobileAppController({ bridge, loadPageData: false }) : null;
const subscribe = (notify: () => void) => controller?.subscribe(notify) ?? (() => {});
const snapshot = () => controller?.getSnapshot() ?? null;
function takeLink() {
  const hash = location.hash;
  if (!/(?:#|&)(?:pair(?:_url)?|center-invite|center_invite_url)=/.test(hash)) return "";
  history.replaceState(null, "", location.pathname + location.search);
  return hash;
}
function extractCenterInviteFromHash(rawHash: string): string {
  if (!rawHash) return "";
  const cleaned = rawHash.startsWith("#") ? rawHash.slice(1) : rawHash;
  if (cleaned.startsWith("center_invite_url=")) {
    const embedded = new URLSearchParams(cleaned).get("center_invite_url") || "";
    if (embedded && parseCenterInviteLink(embedded)) return embedded;
    return "";
  }
  if (parseCenterInviteLink(rawHash)) return rawHash;
  if (typeof location !== "undefined" && parseCenterInviteLink(location.origin + rawHash)) {
    return location.origin + rawHash;
  }
  return "";
}
const FIRST_RUN_KEY = "memobaton.mobile.first_run_done";
function hasCompletedFirstRun(): boolean {
  try { return localStorage.getItem(FIRST_RUN_KEY) === "1"; } catch { return false; }
}
function markFirstRunDone() {
  try { localStorage.setItem(FIRST_RUN_KEY, "1"); } catch {}
}
const initial = takeLink();
type Preview = { secret: string; baseUrl: string; preview: PairingPreviewResult };
export function App() {
  const state = useSyncExternalStore(subscribe, snapshot);
  const [s, enter] = useState<MobileSession>();
  useHubName(s);
  const [offline, setOffline] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [adding, setAdding] = useState(false);
  useLayoutEffect(() => s?.protectView(), [s]);
  const [pending, show] = useState<Preview>();
  const [pendingInvite, setPendingInvite] = useState<{
    url: string;
    preview?: { display_name: string; base_url: string; issuer_instance_id: string };
    busy: boolean;
    error: string;
  } | null>(null);
  const [showFirstRun, setShowFirstRun] = useState<boolean>(
    () => !!controller && !initial && !hasCompletedFirstRun(),
  );
  const [error, fail] = useState("");
  const [, refreshCapabilities] = useState(0);
  const [redeemed, setRedeemed] = useState(false);
  const [busy, wait] = useState(true);
  const [centers, setCenters] = useState(false);
  const [recorderOpen, setRecorderOpen] = useState(false);
  const nativeRecorder = s && state?.bridgeKind === "android_webview" &&
    (permissions(s.identity).canRecord || state.recorder.status !== "idle");
  useRecorderUpdates(nativeRecorder ? controller : null, state);
  // Native queue uploads do not go through the UI client's write callback.
  const uploaded = state?.recorder.uploadedClips;
  const lastUpload = useRef({ session: s, uploaded });
  useEffect(() => {
    const before = lastUpload.current;
    if (s && before.session === s && uploaded !== before.uploaded) s.voiceSnapshots.invalidate();
    lastUpload.current = { session: s, uploaded };
  }, [s, uploaded]);
  const [diagnosis, diagnose] = useState("");
  const [checkingCenter, setCheckingCenter] = useState(false);
  const returnTo = useRef("today");
  const [raw, setRaw] = useState("");
  const active = useRef<MobileSession | null>(null);
  const seq = useRef(0);
  const hubHoldTimer = useRef<number>(0);
  const hubHoldOrigin = useRef<{ x: number; y: number } | null>(null);
  const hubSuppressUntil = useRef<number>(0);
  function clearHubHold() {
    if (hubHoldTimer.current) {
      window.clearTimeout(hubHoldTimer.current);
      hubHoldTimer.current = 0;
    }
    hubHoldOrigin.current = null;
  }
  function leave(message = "", forget = false, keepPreview = false) {
    ++seq.current;
    setCheckingCenter(false);
    if (forget) active.current?.forget();
    active.current?.close();
    active.current = null;
    setRecorderOpen(false);
    returnTo.current = "today";
    enter(undefined);
    diagnose("");
    fail(message);
    // Expiry belongs to the old session. A new, anonymously verified link still needs confirmation.
    if (!keepPreview) show(undefined);
    wait(false);
    setCenters(false);
    setDetailsOpen(false);
    setAdding(false);
    setRaw("");
  }
  async function run(fn: () => Promise<unknown>) {
    const generation = ++seq.current;
    fail("");
    diagnose("");
    wait(true);
    try {
      await fn();
    } catch (e) {
      if (seq.current === generation)
        fail(
          e instanceof ApiError
            ? pairingError(e.code) ||
                (e.status === 403
                  ? ui("当前设备没有所需权限", "Device missing required access")
                  : e.status >= 500
                    ? ui("中心服务暂不可用，请稍后重试", "Hub unavailable. Try later.")
                    : errorText(e))
            : e instanceof DisplayError
              ? e.message
              : ui("无法连接中心，请检查网络后重试", "Cannot connect. Check network and retry."),
        );
    } finally {
      if (seq.current === generation) wait(false);
    }
  }
  async function connect(token?: string, expected?: string, keepOverlay = false) {
    const generation = seq.current;
    const t = snapshot()?.activeTarget;
    const next = createSession(controller, () => {
      if (active.current === next) leave(ui("授权已失效或中心已更换，请重新连接", "Grant expired or hub changed. Reconnect."), true, true);
    });
    try {
      await next.open(controller, token, expected || t?.instanceId || undefined);
    } catch (e) {
      next.close();
      throw e;
    }
    if (seq.current !== generation) {
      next.close();
      return next;
    }
    setOffline(false);
    controller?.noteConnection(next.target, true);
    if (!controller && token) next.remember();
    diagnose("");
    setRedeemed(false);
    returnTo.current = "today";
    active.current?.close();
    active.current = next;
    enter(next);
    if (!keepOverlay) {
      show(undefined);
      setCenters(false);
      setDetailsOpen(false);
      setAdding(false);
      setRaw("");
    }
    return next;
  }
  async function preview(raw: string) {
    const generation = seq.current;
    show(undefined);
    const link = pairing(raw, apiBase(new URL(location.href)), !!controller);
    let p;
    if (controller) {
      const r = await controller.previewPairingUrl(
        link.baseUrl + "/#pair=" + encodeURIComponent(link.secret),
      );
      if (!r.ok) throw new DisplayError(r.error);
      p = controller.getSnapshot().pairingPreview?.preview;
    } else {
      const anon = createSession(null, () => {});
      try {
        p = await anon.client.previewPairingLink(link.secret);
      } finally {
        anon.close();
      }
    }
    if (!p?.valid || !p.instance_id || !p.scopes?.length)
      throw new DisplayError(pairingError(p?.reason || p?.code) || ui("链接无效、已过期或已使用，请获取新链接", "Invalid, expired or used link. Get a new link."));
    if (!acceptsClientPairing(p, !!controller))
      throw new DisplayError(ui("此用途不适用于当前设备，请使用客户端链接", "Wrong link type for this device. Use a client link."));
    if (seq.current === generation) {
      show({ ...link, preview: p });
      setRaw("");
    }
  }
  async function claim() {
    if (!pending) return;
    const { secret, preview: p } = pending;
    if (controller) {
      const current = controller.getSnapshot().pairingPreview;
      if (current?.secret !== secret || current.preview.instance_id !== p.instance_id)
        throw new DisplayError(ui("链接已变化，请重新配对", "Link changed. Pair again."));
      const result = await controller.claimPairing({
        expectedPurpose: p.purpose,
        deviceName: p.display_name?.trim() || undefined,
      });
      if (!result.ok) throw new DisplayError(result.error);
      markFirstRunDone();
      setShowFirstRun(false);
      active.current?.close();
      active.current = null;
      enter(undefined);
      show(undefined);
      setRedeemed(true);
      await connect(undefined, p.instance_id);
    } else {
      const anon = createSession(null, () => {});
      try {
        const result = await anon.client.claimPairingLink({
          secret,
          expected_instance_id: p.instance_id,
          expected_purpose: p.purpose,
          device_name: ui("移动浏览器", "Mobile browser"),
        });
        if (!matchesPreview(p, result)) throw new DisplayError(ui("配对信息与预览不符", "Pairing differs from preview"));
        markFirstRunDone();
        setShowFirstRun(false);
        active.current?.close();
        active.current = null;
        enter(undefined);
        show(undefined);
        rememberPair(anon.target.baseUrl, result.instance_id, result.token);
        setRedeemed(true);
        await connect(undefined, result.instance_id);
      } finally {
        anon.close();
      }
    }
  }
  async function start(keepOverlay = false) {
    if (controller && snapshot()?.activeTarget.mode === "local") {
      await controller.refreshDeviceState();
      if (!snapshot()?.localHost.running) await controller.startLocalHost();
      for (let i = 0; i < 40 && !snapshot()?.localHost.localAuthReady; i++) {
        await new Promise((resolve) => setTimeout(resolve, 250));
        await controller.refreshDeviceState();
      }
      if (!snapshot()?.localHost.localAuthReady) throw new DisplayError(ui("本机中心尚未就绪，请重试", "Local hub not ready. Try again."));
    }
    return connect(undefined, undefined, keepOverlay);
  }
  async function ensureLocalHubForCenterJoin(): Promise<MobileSession | null> {
    if (!controller) {
      return active.current || (await start(true));
    }
    const snap = snapshot();
    if (snap && snap.recorder.status !== "idle") {
      throw new DisplayError(ui("请先结束当前录音，再将本机加入组网。", "Stop recording before joining a center group on this device."));
    }
    const localTarget = snap?.targets.find((t) => t.mode === "local");
    if (!localTarget) {
      throw new DisplayError(ui("未找到本机中心宿主。", "Local hub target is unavailable."));
    }
    if (snap?.activeTarget.mode !== "local") {
      // Explicitly switch to the local host so joining never operates on a remote hub!
      active.current?.close();
      active.current = null;
      enter(undefined);
      await controller.switchTarget(localTarget.id, { force: true });
    }
    await controller.refreshDeviceState();
    if (!snapshot()?.localHost.running) {
      await controller.startLocalHost();
    }
    for (let i = 0; i < 40 && !snapshot()?.localHost.localAuthReady; i++) {
      await new Promise((resolve) => setTimeout(resolve, 250));
      await controller.refreshDeviceState();
    }
    if (!snapshot()?.localHost.localAuthReady) {
      throw new DisplayError(ui("本机中心尚未就绪，请重试。", "Local hub is not ready yet. Please retry."));
    }
    if (active.current && active.current.target.mode === "local" && !active.current.closed) {
      return active.current;
    }
    return connect(undefined, snapshot()?.localHost.instanceId || undefined, true);
  }
  async function openCenterInvite(inviteUrl: string) {
    const parsed = parseCenterInviteLink(inviteUrl);
    if (!parsed) throw new DisplayError(ui("组网邀请链接格式无效", "Invalid center invite link"));
    setPendingInvite({ url: inviteUrl, busy: true, error: "" });
    setAdding(false);
    setRaw("");
    setCenters(true);
    let session: MobileSession | null = null;
    try {
      session = await ensureLocalHubForCenterJoin();
      if (!session) {
        setPendingInvite({
          url: inviteUrl,
          busy: false,
          error: ui("本机中心尚未连接，请重试。", "Local hub is not connected yet. Please retry."),
        });
        return;
      }
      const p = await session.client.previewCenterInvite(inviteUrl);
      setPendingInvite({ url: inviteUrl, preview: p, busy: false, error: "" });
    } catch (err) {
      setPendingInvite({ url: inviteUrl, busy: false, error: errorText(err) });
    }
  }
  async function joinCenterInvite() {
    if (!pendingInvite || !pendingInvite.preview) return;
    setPendingInvite((prev) => prev ? { ...prev, busy: true, error: "" } : null);
    try {
      const session = await ensureLocalHubForCenterJoin();
      if (!session) throw new DisplayError(ui("本机中心尚未连接", "Local hub is not connected"));
      await session.client.joinCenterGroup({
        url: pendingInvite.url,
        display_name: session.hubName || localHubLabel,
      });
      markFirstRunDone();
      setShowFirstRun(false);
      setPendingInvite(null);
      setCenters(false);
    } catch (err) {
      setPendingInvite((prev) => prev ? { ...prev, busy: false, error: errorText(err) } : null);
    }
  }
  useEffect(() => {
    void run(async () => {
      await controller?.boot();
      const initialInvite = extractCenterInviteFromHash(initial);
      if (initialInvite) {
        await openCenterInvite(initialInvite);
      } else if (initial) {
        await preview(initial);
      } else if (controller && !hasCompletedFirstRun()) {
        const snap = controller.getSnapshot();
        const hasRemote = snap.targets.some((t) => t.mode === "remote" && t.status !== "unauthorized");
        const hasExistingLocalHost = Boolean(snap.localHost.instanceId) || snap.localHost.localAuthReady;
        if (hasRemote || hasExistingLocalHost) {
          markFirstRunDone();
          setShowFirstRun(false);
          try { await start(); } catch (e) { if (!(e instanceof ApiError && e.status === 401)) throw e; }
        }
      } else {
        try {
          await start();
        } catch (e) {
          if (controller || !(e instanceof ApiError && e.status === 401)) throw e;
        }
      }
    });
    const link = (e: Event) => {
      const rawHash = (e as CustomEvent).detail?.hash || takeLink();
      if (!rawHash) return;
      const inv = extractCenterInviteFromHash(rawHash);
      if (inv) {
        setRecorderOpen(false);
        void run(() => openCenterInvite(inv));
        return;
      }
      setRecorderOpen(false);
      setCenters(true);
      void run(() => preview(rawHash));
    };
    const scanFailed = (e: Event) =>
      fail((e as CustomEvent).detail?.message || ui("无法读取二维码，请粘贴完整配对链接", "Cannot read QR code. Paste the full pairing link."));
    window.addEventListener("memobaton:pair-error", scanFailed);
    const update = (e: Event) =>
      void controller
        ?.handleNativeStateChange((e as CustomEvent).detail?.reason)
        .catch(() => fail(ui("设备状态读取失败，请重试", "Cannot read device status. Retry.")));
    window.addEventListener("hashchange", link);
    window.addEventListener("memobaton:pair", link);
    window.addEventListener("memobaton:native-state", update);
    return () => {
      window.removeEventListener("memobaton:pair-error", scanFailed);
      window.removeEventListener("hashchange", link);
      window.removeEventListener("memobaton:pair", link);
      window.removeEventListener("memobaton:native-state", update);
      active.current?.close();
      controller?.dispose();
    };
  }, []);
  useEffect(() => {
    if (!s) return;
    let checking = false;
    async function refresh() {
      if (!s || document.hidden || checking || s.closed) return;
      void controller?.refreshDeviceState();
      if (s.remoteSnapshots) return;
      checking = true;
      try {
        const id = await s.identify();
        if (active.current !== s) return;
        setOffline(false);
        controller?.noteConnection(s.target, true);
        if (!s.hasSameAccess(id)) leave(ui("身份或授权范围已变化，请重新连接", "Identity or permissions changed. Reconnect."), true);
        else {
          if (s.updateCapabilities(id)) refreshCapabilities((v) => v + 1);
        }
      } catch (e) {
        if (active.current === s && e instanceof ApiError && [401, 403, 409].includes(e.status))
          leave(ui("当前授权已失效，请重新连接", "Access expired. Reconnect."), true);
        else if (active.current === s) {
          setOffline(true);
          controller?.noteConnection(s.target, false);
        }
      } finally {
        checking = false;
      }
    }
    function storageChanged(event: StorageEvent) {
      if (!controller && s && (!event.key || event.key === "memobaton.mobile.session." + s.target.id))
        leave(ui("此设备的登录状态已变化，请重新连接", "Sign-in changed on this device. Reconnect."));
    }
    window.addEventListener("storage", storageChanged);
    const timer = setInterval(refresh, 60000);
    document.addEventListener("visibilitychange", refresh);
    window.addEventListener("online", refresh);
    window.addEventListener("pageshow", refresh);
    return () => {
      window.removeEventListener("storage", storageChanged);
      clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
      window.removeEventListener("online", refresh);
      window.removeEventListener("pageshow", refresh);
    };
  }, [s]);
  function cancel() {
    if (checkingCenter) {
      ++seq.current;
      setCheckingCenter(false);
      wait(false);
    }
    setCenters(false);
    setDetailsOpen(false);
    setAdding(false);
    controller?.clearPairingState();
    show(undefined);
    fail("");
    setRaw("");
  }
  useEffect(() => {
    if (!centers && !pending) return;
    function back(e: Event) {
      e.preventDefault();
      const dialog = document.querySelector("dialog[open]");
      if (dialog) dialog.dispatchEvent(new Event("cancel", { cancelable: true }));
      else if (!busy || checkingCenter) cancel();
    }
    window.addEventListener("memobaton:back", back);
    return () => window.removeEventListener("memobaton:back", back);
  }, [centers, busy, pending, checkingCenter]);
  if (s && !centers && !pending && !pendingInvite && !showFirstRun)
    return (
      <Suspense fallback={<p className="empty">{ui("读取中…", "Loading…")}</p>}>
        {s.target.mode === "local" && !pending && device?.openBackgroundSettings && (
          <BackgroundGuide openSettings={(page) => device?.openBackgroundSettings?.(page)} />
        )}
        <RuleUpdates key={s.viewId} s={s}>
          <Workspace
            key={s.viewId}
            s={s}
            controller={controller}
            snapshot={state}
            initial={returnTo.current}
            recorderOpen={recorderOpen}
            showRecorder={setRecorderOpen}
            centers={(page) => {
              setRecorderOpen(false);
              returnTo.current = page;
              setCenters(true);
            }}
          />
        </RuleUpdates>
      </Suspense>
    );
  const restricted = s && permissions(s.identity).restricted;
  const target = state?.activeTarget;
  const connected = !!s && !offline && (!state || (target?.status === "online" &&
    (target.mode !== "local" || state.localHost.running)));
  const local = target ? target.mode === "local" : backendAddressKind(location.origin) === "loopback";
  const remoteLabel = ui("远程记忆中心", "Remote hub");
  const localLabel = (name?: string | null) => name ? name + ui("（本机）", " (this device)") : localHubLabel;
  const queued = state?.recorder.queuedByTarget ?? {};
  const savedPair = pending && state?.targets.some((x) =>
    x.mode === "remote" && x.instanceId === pending.preview.instance_id && x.baseUrl === pending.baseUrl);
  const locked = busy || (!!state && state.recorder.status !== "idle");
  return (
    <div className="A connectPage" id="app">
      <main>
        {nativeRecorder && centers && (
          <RecorderIndicator recorder={state.recorder} disabled={busy && !checkingCenter} open={() => {
            setRecorderOpen(returnTo.current !== "recorder");
            cancel();
          }} />
        )}
        <div className="body">
          <div className="brand">
            <img src="./logo.png" width="36" height="36" alt="" />
            {ui("续记", "MemoBaton")}
          </div>
          <div className="top">
            {s && (
              <button disabled={busy && !checkingCenter} className="backArrow" aria-label={ui("返回", "Back")} onClick={cancel}>
                <Icon name="arrow-left" />
              </button>
            )}
            <h1>{ui("记忆中心", "Memory hub")}</h1>
          </div>
          <div className="scopeNote">{ui("仅切换本机连接。记忆、设备和授权按中心独立保存。", "Switches this device only. Hubs keep separate memories, devices and grants.")}</div>
          {!s && !pending && !redeemed && !busy && <p>{controller
            ? ui("可独立使用，或从其他中心的「已连接设备」获取链接。", "Use locally or get a link from Devices on another hub.")
            : ui("从目标中心的「已连接设备」获取移动端链接，或用令牌登录。", "Get a mobile link from Devices on the target hub or use a token.")}</p>}
          {backendAddressKind(pending?.baseUrl ?? target?.baseUrl ?? apiBase(new URL(location.href))) ===
            "lan-http" && (
            <p className="warn-text">
              {ui("局域网 HTTP 会明文传输凭据和内容。请仅在可信网络中连接，并核对中心地址。", "LAN HTTP sends credentials and content in plain text. Use a trusted network and verify the address.")}
            </p>
          )}
          {error && (
            <p role="alert" ref={(el) => el?.scrollIntoView({ block: "nearest" })}>
              {error}
            </p>
          )}
          {pendingInvite && (
            <section className="box settings" role="dialog" aria-label={ui("加入记忆中心组网", "Join center group")}>
              <h2>{ui("加入记忆中心组网", "Join center group")}</h2>
              {pendingInvite.busy && !pendingInvite.preview && <p>{ui("正在核对对方身份…", "Verifying peer identity…")}</p>}
              {pendingInvite.error && <p role="alert">{pendingInvite.error}</p>}
              {pendingInvite.preview && (
                <>
                  <p>
                    <small>
                      {controller
                        ? ui("加入设备（本机）：", "Joining device (local): ") + (s?.target.mode === "local" ? (s.hubName || localHubLabel) : localHubLabel)
                        : ui("加入设备（当前网页）：", "Joining device (current hub): ") + (s?.hubName || location.host)}
                    </small>
                    <br />
                    <strong>{ui("对方中心：", "Peer hub: ")}{pendingInvite.preview.display_name || ui("对方记忆中心", "Remote center")}</strong>
                    <br />
                    <small>{ui("地址：", "Address: ")}{pendingInvite.preview.base_url}</small>
                    <br />
                    <small>{ui("实例：", "Instance: ")}{pendingInvite.preview.issuer_instance_id}</small>
                  </p>
                  <p>
                    {ui(
                      "加入后，两台设备将自动合并并同步记忆、项目、待办和共享设置。录音等原始文件默认保留在原设备。",
                      "After joining, both devices will automatically merge and sync memories, projects, todos, and shared settings. Raw recordings stay on their original device by default.",
                    )}
                  </p>
                </>
              )}
              <footer>
                <button disabled={pendingInvite.busy} onClick={() => setPendingInvite(null)}>
                  {ui("取消", "Cancel")}
                </button>
                {pendingInvite.preview && (
                  <button className="primary" disabled={pendingInvite.busy} onClick={() => void run(joinCenterInvite)}>
                    {pendingInvite.busy ? ui("加入中…", "Joining…") : ui("加入并同步", "Join & sync")}
                  </button>
                )}
              </footer>
            </section>
          )}
          {showFirstRun && !adding && !pending && !pendingInvite && (
            <section className="box settings" aria-label={ui("首次使用选择", "First-run setup")}>
              <h2>{ui("选择使用方式", "How do you want to use MemoBaton?")}</h2>
              <div style={{ display: "grid", gap: 10 }}>
                <button
                  type="button"
                  className="primary"
                  disabled={busy}
                  onClick={() => {
                    setAdding(true);
                  }}
                >
                  {ui("加入已有记忆中心组网（扫码或粘贴邀请）", "Join an existing center group (scan or paste invite)")}
                </button>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    markFirstRunDone();
                    setShowFirstRun(false);
                    if (s) setCenters(false);
                    else void run(start);
                  }}
                >
                  {ui("独立使用本机中心", "Use standalone on this device")}
                </button>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    setAdding(true);
                  }}
                >
                  {ui("仅连接远程记忆中心（不启动本机存储）", "Connect to a remote hub only")}
                </button>
              </div>
            </section>
          )}
          {redeemed && !s && <p>{ui("已兑换并保存设备授权，可直接重试连接。", "Device grant saved. Retry the connection.")}</p>}
          <div className="duo">
            <section className="box settings">
              <div className="connectionHeader">
                <strong>{ui("当前连接", "Current hub")}</strong>
                {s && <button className="link" aria-expanded={detailsOpen} onClick={() => setDetailsOpen(!detailsOpen)}>
                  {ui("连接详情", "Details")}
                </button>}
                {connected && <HubName s={s} disabled={busy} />}
              </div>
              <div className="centerChoice selected">
                <Icon name={local ? "monitor-smartphone" : "server"} size={21} />
                <span>
                  {connected
                    ? local ? localLabel(s.hubName) : remoteLabel + (s.hubName ? " · " + s.hubName : "")
                    : busy ? ui("正在连接…", "Connecting…") : ui("未连接", "Disconnected")}
                </span>
              </div>
              {s && detailsOpen && <div>
                <p className="centerHint">{s.identity.source} · {s.target.baseUrl}<br />{ui("授权范围", "Permissions")}　{s.identity.scopes.join(" · ")}</p>
                <button className="link" disabled={busy} onClick={() => void run(async () => {
                  const id = await s.identify();
                  if (s !== active.current) return;
                  if (!s.hasSameAccess(id)) return leave(ui("授权范围已变化，请重新连接", "Permissions changed. Reconnect."));
                  setOffline(false);
                  controller?.noteConnection(s.target, true);
                  s.updateCapabilities(id);
                  diagnose(ui("身份已验证 · ", "Verified · ") + id.source + ui(" · 当前中心 ", " · Current hub ") + s.target.instanceId);
                })}>{ui("检查连接与权限", "Check connection and access")}</button>
                {!controller && <small className="signOutNote">{ui("退出仅清除本机登录。撤权请在原中心「已连接设备」移除配对。", "Sign-out is local. To revoke access, remove the pairing in Devices on the original hub.")}</small>}
                {!controller && <button className="link" onClick={() => leave("", true)} disabled={locked}>
                  {ui("退出登录", "Sign out")}
                </button>}
              </div>}
              {s?.target.mode === "local" && !pending && device?.openBackgroundSettings && (
                <BackgroundGuide manual openSettings={(page) => device?.openBackgroundSettings?.(page)} />
              )}
              {state && state.recorder.queuedClips > 0 && (
                <div className="centerHint">
                  <p>{ui("待补传", "Pending upload")} {state.recorder.queuedClips} {ui("段。远程录音会自动补传到原中心，撤销原授权将中止补传。", " clips. Remote clips upload automatically to the original hub. Revoking the original grant stops uploads.")}</p>
                  {local && s && controller && (state.recorder.queuedForCurrent ?? 0) > 0 && (
                    <button className="link" disabled={locked || state.recorder.retryState === ui("正在补传…", "Retrying uploads…")} onClick={() => void run(async () => {
                      await controller.triggerSync();
                      diagnose(ui("已请求补传，请在语音页核对剩余片段。", "Upload requested. Check remaining clips in Voice."));
                    })}>{ui("用当前授权补传", "Retry with current grant")}</button>
                  )}
                </div>
              )}
              {!controller && !s && (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    const input = e.currentTarget.elements.namedItem("token") as HTMLInputElement;
                    const token = input.value.trim();
                    input.value = "";
                    void run(() => connect(token));
                  }}
                >
                  <label>
                    {ui("访问令牌", "Access token")}
                    <input
                      type="password"
                      autoComplete="current-password"
                      name="token"
                    />
                  </label>
                  <button className="primary" disabled={busy}>
                    {ui("连接", "Connect")}
                  </button>
                </form>
              )}
              {!restricted && (controller || s) && <h2>{ui("记忆中心列表", "Memory hubs")}</h2>}
              {controller &&
                !restricted &&
                state?.targets.some((x) => {
                  if (x.mode !== "remote" || !x.baseUrl) return false;
                  const current = x.id === target?.id;
                  const authorized =
                    x.status !== "unauthorized" &&
                    !!controller.device.credentials.get(x.credentialRef || x.id);
                  return current || authorized || !!queued[x.id];
                }) && (
                  <small>{ui("点击切换，长按远程中心可删除连接", "Tap to switch; long-press a remote hub to remove")}</small>
                )}
              {!controller && s && !restricted && (
                <div className="centerChoice">
                  <Icon name={local ? "monitor-smartphone" : "server"} />
                  <span>
                    {local ? localLabel(s.hubName) : s.hubName || new URL(s.target.baseUrl).host}
                    <small>{ui("已获授权", "Authorized")} · {connected ? ui("已连接", "Connected") : ui("未连接", "Disconnected")}</small>
                  </span>
                </div>
              )}
              {controller &&
                !restricted &&
                state?.targets
                  .filter(x => x.mode === "local" || x.baseUrl)
                  .map((x) => {
                    const current = x.id === target?.id;
                    const authorized = x.mode === "remote" && x.status !== "unauthorized" &&
                      !!controller.device.credentials.get(x.credentialRef || x.id);
                    if (!current && x.mode === "remote" && !authorized && !queued[x.id]) return null;
                    const online = current && connected;
                    const recordingActive = !!state && state.recorder.status !== "idle";
                    const boundRecording = x.id === state?.recorder.boundTargetId;
                    const name = current && s ? s.hubName : savedHubName(x.instanceId);
                    const displayLabel = x.mode === "local" ? localLabel(name) : remoteLabel + " · " + (name || x.label);
                    const canDelete = x.mode === "remote" && (!recordingActive || (!current && !boundRecording));
                    const triggerDelete = () => {
                      if (busy || !canDelete) return;
                      const pendingCount = queued[x.id] || 0;
                      const warn = pendingCount
                        ? ui(`\n该中心仍有 ${pendingCount} 段待补传录音，删除后本地将不再自动补传。`, `\n${pendingCount} pending clips will no longer retry automatically.`)
                        : "";
                      if (!window.confirm(ui(`删除远程中心连接「${name || x.label}」（${x.baseUrl}）？${warn}`, `Remove remote hub "${name || x.label}" (${x.baseUrl})?${warn}`))) {
                        return;
                      }
                      void run(async () => {
                        const res = await controller.removeTarget(x.id);
                        if (!res.removed) {
                          if (res.error) throw new DisplayError(res.error);
                          return;
                        }
                        if (res.switchedTo) {
                          leave();
                          await run(start);
                        }
                      });
                    };
                    return (
                      <button
                        key={x.id}
                        className="centerChoice"
                        aria-current={online ? "true" : undefined}
                        disabled={busy || (!canDelete && locked)}
                        onContextMenu={canDelete ? (e) => e.preventDefault() : undefined}
                        onPointerDown={
                          canDelete
                            ? (e) => {
                                if (!e.isPrimary || (e.pointerType === "mouse" && e.button !== 0)) return;
                                clearHubHold();
                                hubHoldOrigin.current = { x: e.clientX, y: e.clientY };
                                hubHoldTimer.current = window.setTimeout(() => {
                                  hubHoldTimer.current = 0;
                                  hubHoldOrigin.current = null;
                                  hubSuppressUntil.current = Date.now() + 800;
                                  triggerDelete();
                                }, 500);
                              }
                            : undefined
                        }
                        onPointerMove={
                          canDelete
                            ? (e) => {
                                if (!hubHoldOrigin.current) return;
                                if (
                                  Math.hypot(e.clientX - hubHoldOrigin.current.x, e.clientY - hubHoldOrigin.current.y) > 10
                                ) {
                                  clearHubHold();
                                }
                              }
                            : undefined
                        }
                        onPointerUp={canDelete ? clearHubHold : undefined}
                        onPointerCancel={canDelete ? clearHubHold : undefined}
                        onPointerLeave={canDelete ? clearHubHold : undefined}
                        onClick={() => {
                          if (Date.now() < hubSuppressUntil.current) return;
                          if (locked || online) return;
                          if (current) return void run(start);
                          void run(async () => {
                            if (x.mode === "remote") {
                              const generation = seq.current;
                              setCheckingCenter(true);
                              try {
                                await controller.checkRemoteCenter(x);
                              } finally {
                                if (seq.current === generation) setCheckingCenter(false);
                              }
                              if (seq.current !== generation) return;
                            }
                            leave();
                            await run(async () => {
                              await controller.switchTarget(x.id, { force: true });
                              await start();
                            });
                          });
                        }}
                      >
                        <Icon name={x.mode === "local" ? "monitor-smartphone" : "server"} />
                        <span>
                          {displayLabel}
                          {pairingSuffix(state.targets, x.id)}
                          <small>
                            {x.mode === "local"
                              ? state.localHost.running ? ui("已启用", "Enabled") : ui("未启用", "Disabled")
                              : !authorized
                                ? ui("需重新授权", "Authorization required") : ui("已获授权", "Authorized")}
                            {" · "}{online ? ui("已连接", "Connected") : ui("未连接", "Disconnected")}
                          </small>
                          {x.mode === "remote" && <small>{x.baseUrl}</small>}
                          {!!queued[x.id] && <small>{ui("待补传", "Pending uploads")} {queued[x.id]} {ui("段", " clips")}</small>}
                        </span>
                        {!online && <Icon name="chevron-right" />}
                      </button>
                    );
                  })}
              {diagnosis && <p role="status">{diagnosis}</p>}
              {!connected && (controller || error || redeemed || (offline && s)) && !pending && (
                <button disabled={locked} className="link" onClick={() => void run(start)}>
                  {ui("重新连接", "Reconnect")}
                </button>
              )}
              {locked && !busy && controller && (
                <>
                  <p>{ui("请先结束录音再切换中心。", "Stop recording before switching hubs.")}</p>
                  <button className="link" onClick={() => void run(() => controller.stopRecording())}>
                    {ui("结束录音", "Stop recording")}
                  </button>
                </>
              )}
            </section>
            <section className="box settings">
              {!pending && <button className="primary" disabled={locked} aria-expanded={adding}
                onClick={() => { setAdding(!adding); setRaw(""); }}>
                {ui("连接其他记忆中心", "Connect to another hub")}
              </button>}
              {!controller && adding && !pending && <small>{ui("请在目标中心的网页打开链接，或在此粘贴该中心的链接。", "Open the link on the destination hub’s website. Here you can paste a link for this hub.")}</small>}
              {pending ? (
                <>
                  <p>{pending.baseUrl}</p>
                  <p>
                    {pending.preview.display_name} ·{" "}
                    {pending.preview.purpose === "mobile_client" ? ui("客户端", "Client access") : ui("仅上传录音", "Upload recordings only")}
                  </p>
                  <p>
                    {ui("授权范围", "Permissions")}　{pending.preview.scopes?.join(" · ")}
                    {pending.preview.allowed_sources && (
                      <small>{ui("授权来源", "Allowed sources")}　{pending.preview.allowed_sources.join("、") || ui("无", "None")}</small>
                    )}
                  </p>
                  {savedPair && <p role="status">{ui("新授权不能接管待补传录音。", "The new grant cannot take over pending recordings.")}</p>}
                  {!controller && <p>{ui("配对将保存在此浏览器中。仅在自己的设备上确认，可在记忆中心撤销。", "Pairing is saved in this browser. Confirm only on your device. Revoke access on the hub.")}</p>}
                  <PairingWarning preview={pending.preview} />
                  <footer>
                    <button disabled={busy} onClick={cancel}>
                      {ui("取消", "Cancel")}
                    </button>
                    <button className="primary" disabled={locked} onClick={() => void run(claim)}>
                      {savedPair ? ui("确认新增独立配对", "Add separate pairing") : ui("确认配对", "Confirm pairing")}
                    </button>
                  </footer>
                </>
              ) : adding && (
                <form
                  onSubmit={(e) => {
                    e.preventDefault();
                    const trimmed = raw.trim();
                    if (parseCenterInviteLink(trimmed)) {
                      void run(() => openCenterInvite(trimmed));
                      return;
                    }
                    void run(() => preview(trimmed));
                  }}
                >
                  {controller?.device.scanPairing && (
                    <button
                      type="button"
                      className="line"
                      disabled={locked}
                      onClick={() => controller.device.scanPairing?.()}
                    >
                      <Icon name="scan-search" />
                      {ui("扫描配对码", "Scan pairing code")}
                      <Icon name="chevron-right" />
                    </button>
                  )}
                  <label>
                    {ui("粘贴组网邀请或配对链接", "Paste center invite or pairing link")}
                    <input
                      type="password"
                      name="pair"
                      value={raw}
                      autoComplete="off"
                      onChange={(e) => setRaw(e.target.value)}
                    />
                  </label>
                  <button className="primary" disabled={locked}>
                    {ui("查看授权", "View permissions")}
                  </button>
                </form>
              )}
            </section>
          </div>
        </div>
      </main>
    </div>
  );
}
