/// <reference types="vite/client" />
import { lazy, Suspense, useEffect, useLayoutEffect, useState, useRef } from "react";
import { RuleUpdates } from "../../shared/ui/RuleUpdates";
import { createRoot } from "react-dom/client";
import {
  acceptsClientPairing,
  matchesPreview,
  ApiError,
  backendAddressKind,
  BrowserStorageCredentialStore,
  FetchRequestAdapter,
  MemoBatonClient,
  MemoryCredentialStore,
  parsePairingLink,
  type PairingPreviewResult,
} from "@memobaton/shared";
import { ui } from "../../shared/src/ui.ts";
import { PairingWarning } from "../../shared/ui/PairingOptions";
import { OAuthConsent, consentText } from "./OAuthConsent";
import { Modal } from "../../shared/ui/Modal";
import { HubName, useHubName } from "../../shared/ui/HubName";
import { Session, savedHubName } from "../../shared/ui/session";
import { errorText } from "../../shared/ui/hooks";
import {
  LAN_WARNING,
  loadSavedTargets,
  saveSavedTargets,
  upsertSavedTarget,
  type SavedTargetProfile,
} from "../../shared/ui/domain";
import "../../shared/ui/base.css";
import "./shell.css";

const Desktop = lazy(() => import("./Desktop"));
declare const __PORTS__: string[];
const builtInTargets = __PORTS__.length
  ? __PORTS__.map((port) => ({
      id: location.origin + "/rust-" + port,
      label: "本机 · " + port,
      url: location.origin + "/rust-" + port,
    }))
  : [{ id: location.origin, label: location.host, url: location.origin }];

// A consent fragment belongs only to the issuing hub, never a saved or paired target.
const consenting = location.pathname === "/oauth-consent";
const consentHandle = consenting ? location.hash.slice(1) : "";
if (consenting) {
  history.replaceState(null, "", location.pathname);
  document.documentElement.lang = consentText("zh-CN", "en");
}
const targetCredentialStore = new BrowserStorageCredentialStore();

function isChineseLocale(): boolean {
  return typeof navigator !== "undefined" ? /^zh/i.test(navigator.language || "zh-CN") : true;
}

function Brand() {
  return (
    <div className="brand">
      <img src="./logo.png" width="39" height="39" alt="" />
      <span>MemoBaton</span>
      <b>续记</b>
    </div>
  );
}

function mergeTargetChoices(saved: SavedTargetProfile[]): SavedTargetProfile[] {
  const seen = new Set<string>();
  const out: SavedTargetProfile[] = [];
  for (const item of [...builtInTargets, ...saved]) {
    const cleanUrl = item.url.replace(/\/+$/, "");
    if (seen.has(cleanUrl)) continue;
    seen.add(cleanUrl);
    out.push({ ...item, ...saved.find((x) => x.url === cleanUrl), url: cleanUrl });
  }
  return out;
}

function App() {
  const current = useRef<Session | null>(null);
  const autoConnectTried = useRef(false);
  const [session, set] = useState<Session>(),
    [savedTargets, setSavedTargets] = useState<SavedTargetProfile[]>(() => loadSavedTargets()),
    [target, pick] = useState(0),
    [error, fail] = useState(""),
    [busy, wait] = useState(false);
  const [pendingPair, setPendingPair] = useState<{
    baseUrl: string;
    secret: string;
    preview?: PairingPreviewResult;
    error?: string;
    purposeBlocked?: string;
    consumed?: boolean;
  } | null>(null);

  const allTargets = consenting
    ? [{ id: location.origin, label: location.host, url: location.origin }]
    : mergeTargetChoices(savedTargets);

  useEffect(() => {
    document.title = isChineseLocale() ? "续记 · MemoBaton" : "MemoBaton";
  }, []);

  useEffect(() => {
    const consumeLaunchTicket = (rawHash: string): boolean => {
      if (!rawHash || !rawHash.includes("launch=")) return false;
      // Strip the ticket before any request. Only keep the non-authorizing sample reference.
      const params = new URLSearchParams(rawHash.replace(/^#/, ""));
      const review = params.get("sample") && params.get("instance")
        ? "#" + new URLSearchParams({ sample: params.get("sample")!, instance: params.get("instance")! })
        : "";
      window.history.replaceState(null, "", window.location.pathname + window.location.search + review);
      const ticket = (params.get("launch") || "").trim();
      autoConnectTried.current = true;
      if (!ticket) {
        fail("启动链接无效，请在下方手动输入访问令牌。");
        return true;
      }
      const first = allTargets[0];
      const baseUrl = (first?.url || location.origin).replace(/\/+$/, "");
      const addrKind = backendAddressKind(baseUrl);
      if (addrKind !== "loopback" && addrKind !== "https") {
        fail("启动票据仅限本机或 HTTPS 使用，请通过配对链接连接。");
        return true;
      }
      const launchPath =
        addrKind === "loopback"
          ? "/api/auth/console-launch"
          : "/api/auth/remote-console-launch";
      const label = first?.label || location.host;
      wait(true);
      fail("");
      void (async () => {
        try {
          const res = await fetch(`${baseUrl}${launchPath}`, {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            cache: "no-store",
            redirect: "error",
            body: JSON.stringify({ ticket }),
          });
          if (!res.ok) {
            fail("自动登录链接已失效或已被使用，请重新打开应用或手动输入访问令牌。");
            return;
          }
          const data = (await res.json()) as { token?: string };
          const token = typeof data?.token === "string" ? data.token.trim() : "";
          if (!token) {
            fail("自动登录响应缺少访问令牌，请手动输入访问令牌连接。");
            return;
          }
          const next = new Session(label, baseUrl);
          try {
            await switchToSession(next, token, true);
          } catch (err) {
            next.close();
            if (!current.current) {
              fail(errorText(err));
            }
          }
        } catch {
          fail("无法使用自动登录链接连接后端，请确认服务已启动或手动输入访问令牌。");
        } finally {
          wait(false);
        }
      })();
      return true;
    };

    const inspectHash = () => {
      const rawHash = window.location.hash;
      if (consumeLaunchTicket(rawHash)) return;
      if (!rawHash || !rawHash.includes("pair=")) return;
      // Immediately strip #pair= from the URL bar / history before any network call.
      window.history.replaceState(null, "", window.location.pathname + window.location.search);
      const parsed = parsePairingLink(rawHash, allTargets[0]?.url || location.origin);
      if (!parsed) {
        setPendingPair({ baseUrl: "", secret: "", error: "配对链接格式无效" });
        return;
      }
      setPendingPair({ baseUrl: parsed.baseUrl, secret: parsed.secret });
      const anon = new MemoBatonClient({
        target: {
          id: `pair:${parsed.baseUrl}`,
          credentialRef: `pair:${parsed.baseUrl}`,
          mode: "remote",
          runtime: "rust",
          baseUrl: parsed.baseUrl,
          label: "配对预览",
          status: "connecting",
        },
        requestAdapter: new FetchRequestAdapter({
          fetchImpl: (input, init) => fetch(input, { ...init, cache: "no-store", redirect: "error" }),
        }),
        credentialStore: new MemoryCredentialStore(),
      });
      void anon
        .previewPairingLink(parsed.secret)
        .then((preview) => {
          if (!preview.valid) {
            setPendingPair({
              baseUrl: parsed.baseUrl,
              secret: "",
              error: preview.reason || preview.error || "配对链接无效、已过期或已使用",
            });
            return;
          }
          const allowed = acceptsClientPairing(preview, false);
          setPendingPair({
            baseUrl: parsed.baseUrl,
            secret: allowed ? parsed.secret : "",
            preview,
            purposeBlocked: allowed ? undefined : "请使用客户端链接。此链接尚未兑换。",
          });
        })
        .catch((err) => {
          setPendingPair({
            baseUrl: parsed.baseUrl,
            secret: "",
            error: errorText(err),
          });
        });
    };

    const initialHash = window.location.hash;
    if (!consenting) inspectHash();
    if (!autoConnectTried.current && !initialHash.includes("launch=") && !initialHash.includes("pair=")) {
      autoConnectTried.current = true;
      const first = consenting ? allTargets[0] : savedTargets[0] || allTargets[0];
      pick(
        Math.max(
          0,
          allTargets.findIndex((x) => x.url === first.url),
        ),
      );
      const saved = first ? targetCredentialStore.get(first.url).trim() : "";
      if (first && saved) {
        const next = new Session(first.label, first.url);
        wait(true);
        fail("");
        void switchToSession(next, saved, false)
          .catch((err) => {
            next.close();
            if (!current.current) fail(errorText(err));
            if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
              targetCredentialStore.clear(first.url);
            }
          })
          .finally(() => {
            wait(false);
          });
      }
    }
    if (consenting) return;
    window.addEventListener("hashchange", inspectHash);
    return () => window.removeEventListener("hashchange", inspectHash);
  }, []);

  useLayoutEffect(() => {
    if (!session) return;
    session.expired = () => {
      if (current.current !== session) return;
      reset();
      fail("授权已撤销、范围变化或中心已更换。请核对地址，再使用新授权连接。");
    };
    const restore = session.protectView();
    return () => {
      session.expired = undefined;
      restore();
    };
  }, [session]);

  useEffect(() => {
    if (!session || session.remoteSnapshots) return;
    const ctl = new AbortController();
    let checking = false;
    const verify = async () => {
      if (document.hidden || checking) return;
      checking = true;
      try {
        if (!(await session.verifyAccess(ctl.signal)) && !ctl.signal.aborted) session.expired?.();
      } catch (error) {
        if (!ctl.signal.aborted && error instanceof ApiError && [401, 403, 409].includes(error.status)) session.expired?.();
      } finally {
        checking = false;
      }
    };
    const timer = setInterval(verify, 60000);
    document.addEventListener("visibilitychange", verify);
    window.addEventListener("online", verify);
    window.addEventListener("pageshow", verify);
    return () => {
      ctl.abort();
      clearInterval(timer);
      document.removeEventListener("visibilitychange", verify);
      window.removeEventListener("online", verify);
      window.removeEventListener("pageshow", verify);
    };
  }, [session]);

  function rememberAndEnter(next: Session, token: string, persistToken = false) {
    if (consenting) {
      if (!next.scopes.includes("owner") && !next.scopes.includes("admin")) throw new ApiError(403, { code: "owner_required" });
      current.current = next;
      set(next);
      return;
    }
    const profile: SavedTargetProfile = {
      id: next.target.id,
      label: next.target.label,
      url: next.target.baseUrl,
      instanceId: next.target.instanceId,
    };
    const nextList = upsertSavedTarget(savedTargets, profile);
    setSavedTargets(nextList);
    saveSavedTargets(nextList);
    if (persistToken && token.trim()) {
      targetCredentialStore.set(next.target.baseUrl, token.trim(), { remember: true });
    }
    current.current = next;
    set(next);
  }

  function reset() {
    if (current.current) {
      const { baseUrl, id } = current.current.target;
      pick(Math.max(0, allTargets.findIndex((t) => t.url === baseUrl)));
      if (targetCredentialStore.get(baseUrl) === current.current.credentials.get(id))
        targetCredentialStore.clear(baseUrl);
    }
    history.replaceState(null, "", location.pathname + location.search);
    current.current?.close();
    current.current = null;
    set(undefined);
    fail("");
    wait(false);
  }

  async function switchToSession(next: Session, token: string, persistToken = false) {
    const previous = current.current;
    await next.connect(
      token,
      persistToken ? undefined : savedTargets.find((x) => x.url === next.target.baseUrl)?.instanceId,
    );
    if (current.current === previous) {
      previous?.close();
      rememberAndEnter(next, token, persistToken);
    } else next.close();
  }

  if (session && consenting) {
    return <div className="legacy"><div className="login">
      <form onSubmit={e => e.preventDefault()}>
        <Brand />
        <OAuthConsent s={session} handle={consentHandle} />
      </form>
    </div></div>;
  }
  if (session) {
    return (
      <Workspace
        key={session.viewId}
        s={session}
        savedTargets={allTargets}
        onSwitchTarget={switchToSession}
        onRemoveSaved={(id) => {
          const found = savedTargets.find((x) => x.id === id);
          if (found) targetCredentialStore.clear(found.url);
          const nextList = savedTargets.filter((x) => x.id !== id);
          setSavedTargets(nextList);
          saveSavedTargets(nextList);
        }}
        exit={reset}
      />
    );
  }

  const chosen = allTargets[target] || allTargets[0];
  return (
    <div className="legacy">
      <div className="login">
        <form
          onSubmit={async (e) => {
            e.preventDefault();
            if (busy || !chosen) return;
            const input = e.currentTarget.elements.namedItem("token") as HTMLInputElement;
            const tok = input.value.trim() || targetCredentialStore.get(chosen.url);
            const next = new Session(chosen.label, chosen.url);
            current.current = next;
            wait(true);
            fail("");
            try {
              await next.connect(
                tok,
                input.value.trim() ? undefined : savedTargets.find((x) => x.url === chosen.url)?.instanceId,
              );
              if (current.current === next) rememberAndEnter(next, tok, true);
            } catch (err) {
              next.close();
              if (current.current === next) fail(errorText(err));
            } finally {
              if (current.current === next) wait(false);
            }
          }}
        >
          <Brand />
          {pendingPair && (
            <div className="pair-banner" data-testid="hash-pair-banner">
              <b>检测到一次性配对链接</b>
              {pendingPair.error && <small className="warn-text">{pendingPair.error}</small>}
              {pendingPair.consumed && (
                <small className="warn-text">
                  此一次性配对链接已被消耗，不能再次兑换；请在下方手动输入令牌重试或重新生成配对链接。
                </small>
              )}
              {pendingPair.preview && (
                <>
                  <small>目标实例：{pendingPair.preview?.instance_id}</small>
                  <small>
                    用途：{pendingPair.preview.purpose} · 名称：
                    {pendingPair.preview.display_name || "未命名"}
                  </small>
                  <small>权限：{(pendingPair.preview.scopes || []).join(" · ")}</small>
                  <PairingWarning preview={pendingPair.preview} />
                  {pendingPair.purposeBlocked ? (
                    <>
                      <div className="visibility-banner is-warn" data-testid="pair-purpose-blocked">
                        <strong>此链接不适用于网页控制台</strong>
                        <span>{pendingPair.purposeBlocked}</span>
                      </div>
                      <button type="button" onClick={() => setPendingPair(null)}>
                        知道了
                      </button>
                    </>
                  ) : (
                    <div className="row" style={{ margin: 0 }}>
                      {!pendingPair.consumed && pendingPair.secret && (
                        <button
                          type="button"
                          className="primary"
                          disabled={busy}
                          onClick={async () => {
                            wait(true);
                            fail("");
                            let claimedToken = "";
                            let claimedLabel = pendingPair.baseUrl;
                            try {
                              const anon = new MemoBatonClient({
                                target: {
                                  id: `pair-claim:${pendingPair.baseUrl}`,
                                  credentialRef: `pair-claim:${pendingPair.baseUrl}`,
                                  mode: "remote",
                                  runtime: "rust",
                                  baseUrl: pendingPair.baseUrl,
                                  label: pendingPair.preview?.display_name || "已配对后端",
                                  status: "connecting",
                                },
                                requestAdapter: new FetchRequestAdapter({
                                  fetchImpl: (input, init) => fetch(input, { ...init, cache: "no-store", redirect: "error" }),
                                }),
                                credentialStore: new MemoryCredentialStore(),
                              });
                              const claimed = await anon.claimPairingLink({
                                secret: pendingPair.secret,
                                expected_purpose: pendingPair.preview?.purpose,
                                expected_instance_id: pendingPair.preview?.instance_id,
                              });
                              if (!pendingPair.preview || !matchesPreview(pendingPair.preview, claimed))
                                throw Error("配对信息与预览不符");
                              claimedToken = claimed.token;
                              claimedLabel =
                                claimed.display_name ||
                                claimed.token_name ||
                                claimed.name ||
                                pendingPair.baseUrl;
                              if (claimedToken.trim()) {
                                targetCredentialStore.set(pendingPair.baseUrl, claimedToken.trim(), { remember: true });
                              }
                              // Mark consumed and persist token immediately so a transient
                              // connect() failure never drops an already-minted credential.
                              setPendingPair({
                                baseUrl: pendingPair.baseUrl,
                                secret: "",
                                preview: pendingPair.preview,
                                consumed: true,
                              });
                              const next = new Session(claimedLabel, pendingPair.baseUrl);
                              current.current = next;
                              try {
                                await next.connect(claimedToken, pendingPair.preview?.instance_id);
                              } catch (connectErr) {
                                next.close();
                                if (current.current === next) current.current = null;
                                throw connectErr;
                              }
                              setPendingPair(null);
                              if (current.current === next) rememberAndEnter(next, claimedToken, true);
                            } catch (err) {
                              const msg = errorText(err);
                              fail(
                                claimedToken
                                  ? `配对链接已消耗，但连接后端失败：${msg}。请确认网络后在下方手动输入令牌重试。`
                                  : msg,
                              );
                            } finally {
                              wait(false);
                            }
                          }}
                        >
                          确认配对并连接
                        </button>
                      )}
                      <button type="button" onClick={() => setPendingPair(null)}>
                        {pendingPair.consumed ? "关闭提示" : "取消"}
                      </button>
                    </div>
                  )}
                </>
              )}
              {!pendingPair.preview && !pendingPair.error && <small>正在验证配对链接（未消耗凭证）…</small>}
            </div>
          )}
          <h1>{consenting ? consentText("登录中心以确认 MCP 授权", "Sign in to review MCP access") : "连接记忆后端"}</h1>
          {consenting && <p>{consentText("请确认当前地址为你的中心，并使用所有者令牌登录。本次登录不会保存新令牌。", "Verify your hub address and sign in with its owner token. New tokens are not saved here.")}</p>}
          {!consenting && !pendingPair && !savedTargets.length && (
            <small>首次使用可从桌面应用打开管理界面自动登录。连接已有中心时，请使用该中心的访问令牌。仅在可信设备登录，退出会清除此中心的本机凭据。</small>
          )}
          {chosen && backendAddressKind(chosen.url) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
          {chosen && !backendAddressKind(chosen.url) && <small role="alert">公网连接需要 HTTPS 地址。</small>}
          {consenting ? <strong>{location.origin}</strong> : <label>
            后端
            <select
              disabled={busy}
              value={target}
              onChange={(e) => {
                pick(+e.target.value);
                fail("");
              }}
            >
              {allTargets.map((x, i) => (
                <option value={i} key={x.url}>
                  {x.label}
                </option>
              ))}
            </select>
          </label>}
          <label>
            {consenting ? consentText("访问令牌", "Access token") : "访问令牌"}
            <input
              key={chosen?.url || target}
              name="token"
              disabled={busy}
              type="password"
              autoComplete="off"
              placeholder={consenting ? consentText("所有者令牌", "Owner token") : "留空则尝试使用已保存凭据"}
            />
          </label>
          <button className="primary" disabled={busy}>
            {consenting ? (busy ? consentText("正在验证实例…", "Verifying…") : consentText("连接", "Connect")) : busy ? "正在验证实例…" : "连接"}
          </button>
          <output>{error}</output>
          {!consenting && error && chosen && <InstanceCheck key={chosen.url} target={chosen} />}
        </form>
      </div>
    </div>
  );
}

function InstanceCheck({ target }: { target: SavedTargetProfile }) {
  const [notice, set] = useState("");
  const [busy, wait] = useState(false);
  if (!backendAddressKind(target.url)) return null;
  async function check() {
    const probe = new Session(target.label, target.url);
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), 5000);
    wait(true);
    try {
      const { instance_id } = await probe.client.getInstance(ctl.signal);
      set(!instance_id ? "地址可达，但未返回中心标识。" :
        target.instanceId && target.instanceId !== instance_id
          ? "地址指向另一实例。请核对新中心，勿复用原令牌。"
          : "中心可达 · " + instance_id + "。若登录失败，请检查授权是否已撤销。");
    } catch {
      set("无法读取中心标识。请检查服务是否启动、地址与端口，以及当前网络能否访问。");
    } finally {
      clearTimeout(timer);
      probe.close();
      wait(false);
    }
  }
  return <div>
    <button type="button" disabled={busy} onClick={check}>{busy ? "检测中…" : "检测地址（不发送凭据）"}</button>
    <small role="status">{notice}</small>
  </div>;
}

function TargetManagerModal({
  currentSession,
  targets,
  onSwitch,
  onRemove,
  onLogout,
  onClose,
}: {
  currentSession: Session;
  targets: SavedTargetProfile[];
  onSwitch: (next: Session, token: string, persistToken?: boolean) => Promise<void>;
  onRemove: (id: string) => void;
  onLogout: () => void;
  onClose: () => void;
}) {
  const [pairUrl, setPairUrl] = useState("");
  const pair = parsePairingLink(pairUrl);
  const [newLabel, setNewLabel] = useState("");
  const [newUrl, setNewUrl] = useState("");
  const [newToken, setNewToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");

  async function connectTo(label: string, url: string, token: string, persist = true) {
    if (!backendAddressKind(url)) return setErr("请使用 HTTPS、本机回环或局域网私有 IP 的 HTTP 地址。");
    setBusy(true);
    setErr("");
    const cleanUrl = url.trim().replace(/\/+$/, "");
    const next = new Session(label.trim() || cleanUrl, cleanUrl);
    try {
      await onSwitch(next, token, persist);
      onClose();
    } catch (e) {
      next.close();
      setErr(errorText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      title={ui("记忆中心", "Memory hub")}
      close={() => {
        if (!busy) onClose();
      }}
    >
      <div className="legacy">
        <b style={{ overflowWrap: "anywhere" }}>
          {ui("当前连接", "Current connection")} · {backendAddressKind(currentSession.target.baseUrl) === "loopback"
            ? ui("本机记忆中心", "Local hub") : ui("远程记忆中心", "Remote hub")} · {currentSession.label}
        </b>
        <HubName s={currentSession} disabled={busy} />
        <small>
          {ui("验证通过后才会切换。各中心的记录、授权和设备彼此独立。", "Switch after verification. Hubs keep separate records, grants and devices.")}
        </small>
        <div style={{ marginTop: 12 }}>
          {targets.map((t) => {
            const isCurrent =
              t.url.replace(/\/+$/, "") === currentSession.target.baseUrl.replace(/\/+$/, "");
            const hasCred = Boolean(targetCredentialStore.get(t.url));
            return (
              <article key={t.url} className="split">
                <div>
                  <b>
                    {isCurrent ? currentSession.label : savedHubName(t.instanceId) || t.label}
                    <small>{isCurrent ? ui("已连接", "Connected") : hasCred ? ui("已获授权 · 未连接", "Authorized · Disconnected") : ui("未连接", "Disconnected")}</small>
                  </b>
                  <small className="mono-inline">{t.url}</small>
                  {t.instanceId && <small>实例：{t.instanceId}</small>}
                </div>
                <div className="row" style={{ margin: 0 }}>
                  {isCurrent && <InstanceCheck target={t} />}
                  {!isCurrent && (
                    <button
                      type="button"
                      className="primary"
                      disabled={busy}
                      title={hasCred ? undefined : "请在下方输入令牌后连接"}
                      onClick={() => {
                        if (hasCred) void connectTo(t.label, t.url, targetCredentialStore.get(t.url), false);
                        else {
                          setNewUrl(t.url);
                          setNewLabel(t.label);
                          setNewToken("");
                        }
                      }}
                    >
                      {hasCred ? "切换" : "填入地址"}
                    </button>
                  )}
                  {!isCurrent && (
                    <button type="button" disabled={busy} onClick={() => onRemove(t.id)}>
                      移除
                    </button>
                  )}
                </div>
              </article>
            );
          })}
        </div>

        <details className="details-box">
          <summary>{ui("连接其他记忆中心", "Connect to another hub")}</summary>
          <fieldset disabled={busy}>
            <label>
              {ui("粘贴完整配对链接", "Paste the full pairing link")}
              <input type="password" autoComplete="off" value={pairUrl} onChange={e => setPairUrl(e.target.value)} />
            </label>
            {pair && <small className="mono-inline">{pair.baseUrl}</small>}
            {pair && backendAddressKind(pair.baseUrl) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
            {pairUrl && !pair && <small role="alert">{ui("配对链接格式无效", "Invalid pairing link")}</small>}
            <button type="button" disabled={!pair} onClick={() => {
              if (!pair) return;
              // Keep redemption on the destination hub. Never send the current session's credentials.
              window.open(pair.baseUrl + "/mobile/#pair=" + encodeURIComponent(pair.secret), "_blank", "noopener,noreferrer");
              setPairUrl("");
            }}>{ui("在新标签页查看目标中心授权", "Review access on the other hub in a new tab")}</button>
          </fieldset>
        </details>

        <details className="details-box" open>
          <summary>添加或连接到新后端</summary>
          <fieldset disabled={busy}>
            <input
              aria-label="后端名称"
              placeholder="后端名称（如 家里 Mac）"
              value={newLabel}
              onChange={(e) => setNewLabel(e.target.value)}
            />
            <input
              aria-label="后端地址"
              placeholder="后端地址（如 http://127.0.0.1:18781 或 https://...）"
              value={newUrl}
              onChange={(e) => { setNewUrl(e.target.value); setNewToken(""); }}
            />
            {backendAddressKind(newUrl) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
            <input
              type="password"
              autoComplete="off"
              aria-label="访问令牌"
              placeholder="访问令牌"
              value={newToken}
              onChange={(e) => setNewToken(e.target.value)}
            />
            <button
              type="button"
              className="primary"
              disabled={busy || !newUrl.trim() || !newToken.trim()}
              onClick={() => void connectTo(newLabel, newUrl, newToken, true)}
            >
              {busy ? "正在验证…" : "添加并切换"}
            </button>
          </fieldset>
        </details>

        {err && <output>{err} 当前连接未切换。</output>}
        <div className="row" style={{ marginTop: 12 }}>
          <button type="button" disabled={busy} onClick={onLogout}>
            断开当前连接并返回登录页
          </button>
        </div>
      </div>
    </Modal>
  );
}

function Workspace({
  s,
  savedTargets,
  onSwitchTarget,
  onRemoveSaved,
  exit,
}: {
  s: Session;
  savedTargets: SavedTargetProfile[];
  onSwitchTarget: (next: Session, token: string, persistToken?: boolean) => Promise<void>;
  onRemoveSaved: (id: string) => void;
  exit: () => void;
}) {
  useHubName(s);
  const [switcherOpen, setSwitcherOpen] = useState(false);
  return (
    <>
      <Suspense
        fallback={
          <p className="empty" role="status">
            正在打开记忆中心…
          </p>
        }
      >
        <RuleUpdates key={s.viewId} s={s}>
          <Desktop s={s} switchTarget={() => setSwitcherOpen(true)} />
        </RuleUpdates>
      </Suspense>
      {switcherOpen && (
        <div className="legacy">
          <TargetManagerModal
            currentSession={s}
            targets={savedTargets}
            onSwitch={onSwitchTarget}
            onRemove={onRemoveSaved}
            onLogout={exit}
            onClose={() => setSwitcherOpen(false)}
          />
        </div>
      )}
    </>
  );
}
const invalidConsent = consenting && (
  window.top !== window.self || (location.protocol !== "https:" && backendAddressKind(location.origin) !== "loopback") || !consentHandle ||
  consentHandle === "." || consentHandle === ".." || /[/?#]/.test(consentHandle)
);
createRoot(document.getElementById("root")!).render(invalidConsent
  ? <p role="alert">{consentText("授权链接无效，请从客户端重新连接。", "Invalid authorization link. Reconnect from the client.")}</p>
  : <App />);
