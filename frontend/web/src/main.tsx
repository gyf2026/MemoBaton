/// <reference types="vite/client" />
import "./locale";
import { CanResume, LanguageSwitch } from "./LanguageSwitch";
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
  parseAgentSetupHash,
  parseCenterInviteLink,
  parsePairingLink,
  type PairingPreviewResult,
} from "@memobaton/shared";
import { english, ui } from "../../shared/src/ui.ts";
import { PairingWarning } from "../../shared/ui/PairingOptions";
import { OAuthConsent } from "./OAuthConsent";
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
      label: ui("本机 · ", "Local · ") + port,
      url: location.origin + "/rust-" + port,
    }))
  : [{ id: location.origin, label: location.host, url: location.origin }];

// A consent fragment belongs only to the issuing hub, never a saved or paired target.
const consenting = location.pathname === "/oauth-consent";
const consentHandle = consenting ? location.hash.slice(1) : "";
if (consenting) {
  history.replaceState(null, "", location.pathname);
}
const targetCredentialStore = new BrowserStorageCredentialStore();

function Brand() {
  return (
    <div className="brand">
      <img src="./logo.png" width="39" height="39" alt="" />
      <span>MemoBaton</span>
      {!english && <b>续记</b>}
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
    [hasTokenInput, setHasTokenInput] = useState(false),
    [busy, wait] = useState(false);
  const [pendingPair, setPendingPair] = useState<{
    baseUrl: string;
    secret: string;
    preview?: PairingPreviewResult;
    error?: string;
    purposeBlocked?: string;
    consumed?: boolean;
  } | null>(null);
  const [pendingCenterInvite, setPendingCenterInvite] = useState<string>(() => {
    try { return sessionStorage.getItem("memobaton.pending_center_invite") || ""; } catch { return ""; }
  });

  const allTargets = consenting
    ? [{ id: location.origin, label: location.host, url: location.origin }]
    : mergeTargetChoices(savedTargets);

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
        fail(ui("启动链接无效，请在下方手动输入访问令牌。", "Invalid launch link. Enter your access token below."));
        return true;
      }
      const first = allTargets[0];
      const baseUrl = (first?.url || location.origin).replace(/\/+$/, "");
      const addrKind = backendAddressKind(baseUrl);
      if (addrKind !== "loopback" && addrKind !== "https") {
        fail(ui("启动票据仅限本机或 HTTPS 使用，请通过配对链接连接。", "Launch tickets require localhost or HTTPS. Use a pairing link to connect."));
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
            fail(ui("自动登录链接已失效或已被使用，请重新打开应用或手动输入访问令牌。", "This sign-in link has expired or was already used. Reopen the app or enter your access token."));
            return;
          }
          const data = (await res.json()) as { token?: string };
          const token = typeof data?.token === "string" ? data.token.trim() : "";
          if (!token) {
            fail(ui("自动登录响应缺少访问令牌，请手动输入访问令牌连接。", "Automatic sign-in returned no access token. Enter one manually to connect."));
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
          fail(ui("无法使用自动登录链接连接后端，请确认服务已启动或手动输入访问令牌。", "Automatic sign-in failed. Check that the hub is running or enter your access token."));
        } finally {
          wait(false);
        }
      })();
      return true;
    };

    const inspectHash = () => {
      const rawHash = window.location.hash;
      if (consumeLaunchTicket(rawHash)) return;
      if (rawHash && rawHash.includes("agent-setup=")) {
        const parsedAgent = parseAgentSetupHash(rawHash);
        window.history.replaceState(null, "", window.location.pathname + window.location.search);
        if (parsedAgent) {
          try {
            sessionStorage.setItem("memobaton.pending_agent_setup", JSON.stringify(parsedAgent));
          } catch {}
        }
        return;
      }
      if (rawHash && rawHash.includes("center-invite=")) {
        const candidate = parseCenterInviteLink(rawHash)
          ? rawHash
          : parseCenterInviteLink(location.origin + rawHash)
            ? location.origin + rawHash
            : "";
        window.history.replaceState(null, "", window.location.pathname + window.location.search);
        if (candidate) {
          try { sessionStorage.setItem("memobaton.pending_center_invite", candidate); } catch {}
          setPendingCenterInvite(candidate);
        } else {
          fail(ui("组网邀请链接格式无效", "Invalid center invite link"));
        }
        return;
      }
      if (!rawHash || !rawHash.includes("pair=")) return;
      // Immediately strip #pair= from the URL bar / history before any network call.
      window.history.replaceState(null, "", window.location.pathname + window.location.search);
      const parsed = parsePairingLink(rawHash, allTargets[0]?.url || location.origin);
      if (!parsed) {
        setPendingPair({ baseUrl: "", secret: "", error: ui("配对链接格式无效", "Invalid pairing link") });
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
          label: ui("配对预览", "Pairing preview"),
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
              error: preview.reason || preview.error || ui("配对链接无效、已过期或已使用", "This pairing link is invalid, expired, or already used."),
            });
            return;
          }
          const allowed = acceptsClientPairing(preview, false);
          setPendingPair({
            baseUrl: parsed.baseUrl,
            secret: allowed ? parsed.secret : "",
            preview,
            purposeBlocked: allowed ? undefined : ui("请使用客户端链接。此链接尚未兑换。", "Use a client pairing link. This link has not been redeemed."),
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
    if (!autoConnectTried.current && !initialHash.includes("launch=") && !initialHash.includes("pair=") && !initialHash.includes("center-invite=")) {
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
      fail(ui("授权已撤销、范围变化或中心已更换。请核对地址，再使用新授权连接。", "Access was revoked, permissions changed, or the hub was replaced. Verify the address and reconnect with a new token."));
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
    setHasTokenInput(false);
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
        pendingCenterInvite={pendingCenterInvite}
        clearPendingCenterInvite={() => {
          try { sessionStorage.removeItem("memobaton.pending_center_invite"); } catch {}
          setPendingCenterInvite("");
        }}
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
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", flexWrap: "wrap", gap: 8 }}>
            <Brand />
            {!consenting && !busy && !pendingPair && !hasTokenInput && !new URLSearchParams(location.hash.slice(1)).has("sample") && <LanguageSwitch />}
          </div>
          {pendingPair && (
            <div className="pair-banner" data-testid="hash-pair-banner">
              <b>{ui("检测到一次性配对链接", "One-time pairing link detected")}</b>
              {pendingPair.error && <small className="warn-text">{pendingPair.error}</small>}
              {pendingPair.consumed && (
                <small className="warn-text">
                  {ui("此一次性配对链接已被消耗，不能再次兑换；请在下方手动输入令牌重试或重新生成配对链接。", "This pairing link was already used. Enter your token below or generate a new link.")}
                </small>
              )}
              {pendingPair.preview && (
                <>
                  <small>{ui("目标实例：", "Target instance: ")}{pendingPair.preview?.instance_id}</small>
                  <small>
                    {ui("用途：", "Purpose: ")}{pendingPair.preview.purpose} · {ui("名称：", "Name: ")}
                    {pendingPair.preview.display_name || ui("未命名", "Unnamed")}
                  </small>
                  <small>{ui("权限：", "Permissions: ")}{(pendingPair.preview.scopes || []).join(" · ")}</small>
                  <PairingWarning preview={pendingPair.preview} />
                  {pendingPair.purposeBlocked ? (
                    <>
                      <div className="visibility-banner is-warn" data-testid="pair-purpose-blocked">
                        <strong>{ui("此链接不适用于网页控制台", "This link cannot be used in the web console")}</strong>
                        <span>{pendingPair.purposeBlocked}</span>
                      </div>
                      <button type="button" onClick={() => setPendingPair(null)}>
                        {ui("知道了", "Got it")}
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
                                  label: pendingPair.preview?.display_name || ui("已配对后端", "Paired hub"),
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
                                throw Error(ui("配对信息与预览不符", "Pairing details do not match the preview."));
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
                                  ? ui(
                                      `配对链接已消耗，但连接后端失败：${msg}。请确认网络后在下方手动输入令牌重试。`,
                                      `The link was redeemed, but the connection failed: ${msg}. Check your network and enter your token below to retry.`,
                                    )
                                  : msg,
                              );
                            } finally {
                              wait(false);
                            }
                          }}
                        >
                          {ui("确认配对并连接", "Confirm pairing and connect")}
                        </button>
                      )}
                      <button type="button" onClick={() => setPendingPair(null)}>
                        {pendingPair.consumed ? ui("关闭提示", "Dismiss") : ui("取消", "Cancel")}
                      </button>
                    </div>
                  )}
                </>
              )}
              {!pendingPair.preview && !pendingPair.error && <small>{ui("正在验证配对链接（未消耗凭证）…", "Checking the pairing link without redeeming it…")}</small>}
            </div>
          )}
          <h1>{consenting ? ui("登录中心以确认 MCP 授权", "Sign in to review MCP access") : ui("连接记忆后端", "Connect to your memory hub")}</h1>
          {consenting && <p>{ui("请确认当前地址为你的中心，并使用所有者令牌登录。本次登录不会保存新令牌。", "Verify your hub address and sign in with its owner token. New tokens are not saved here.")}</p>}
          {!consenting && !pendingPair && !savedTargets.length && (
            <small>{ui("首次使用可从桌面应用打开管理界面自动登录。连接已有中心时，请使用该中心的访问令牌。仅在可信设备登录，退出会清除此中心的本机凭据。", "Open the console from the desktop app to sign in automatically, or enter your hub’s access token. Only sign in on a trusted device. Signing out clears this hub’s credentials from this device.")}</small>
          )}
          {chosen && backendAddressKind(chosen.url) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
          {chosen && !backendAddressKind(chosen.url) && <small role="alert">{ui("公网连接需要 HTTPS 地址。", "Public connections require HTTPS.")}</small>}
          {consenting ? <strong>{location.origin}</strong> : <label>
            {ui("后端", "Hub")}
            <select
              disabled={busy}
              value={target}
              onChange={(e) => {
                pick(+e.target.value);
                setHasTokenInput(false);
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
            {ui("访问令牌", "Access token")}
            <input
              key={chosen?.url || target}
              name="token"
              onInput={e => setHasTokenInput(!!e.currentTarget.value)}
              disabled={busy}
              type="password"
              autoComplete="off"
              placeholder={consenting ? ui("所有者令牌", "Owner token") : ui("留空则尝试使用已保存凭据", "Leave blank to use saved credentials")}
            />
          </label>
          <button className="primary" disabled={busy}>
            {busy ? ui("正在验证实例…", "Verifying…") : ui("连接", "Connect")}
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
      set(!instance_id ? ui("地址可达，但未返回中心标识。", "The address is reachable, but no hub ID was returned.") :
        target.instanceId && target.instanceId !== instance_id
          ? ui("地址指向另一实例。请核对新中心，勿复用原令牌。", "This address points to a different instance. Verify the new hub and do not reuse the old token.")
          : ui(
              `中心可达 · ${instance_id}。若登录失败，请检查授权是否已撤销。`,
              `Hub reachable · ${instance_id}. If sign-in fails, check whether access has been revoked.`,
            ));
    } catch {
      set(ui("无法读取中心标识。请检查服务是否启动、地址与端口，以及当前网络能否访问。", "Could not read the hub ID. Check the service, address, port, and network connection."));
    } finally {
      clearTimeout(timer);
      probe.close();
      wait(false);
    }
  }
  return <div>
    <button type="button" disabled={busy} onClick={check}>{busy ? ui("检测中…", "Checking…") : ui("检测地址（不发送凭据）", "Check address without sending credentials")}</button>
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
    if (!backendAddressKind(url)) return setErr(ui("请使用 HTTPS、本机回环或局域网私有 IP 的 HTTP 地址。", "Use HTTPS, or HTTP with localhost or a private LAN IP address."));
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
                  {t.instanceId && <small>{ui("实例：", "Instance: ")}{t.instanceId}</small>}
                </div>
                <div className="row" style={{ margin: 0 }}>
                  {isCurrent && <InstanceCheck target={t} />}
                  {!isCurrent && (
                    <button
                      type="button"
                      className="primary"
                      disabled={busy}
                      title={hasCred ? undefined : ui("请在下方输入令牌后连接", "Enter a token below to connect")}
                      onClick={() => {
                        if (hasCred) void connectTo(t.label, t.url, targetCredentialStore.get(t.url), false);
                        else {
                          setNewUrl(t.url);
                          setNewLabel(t.label);
                          setNewToken("");
                        }
                      }}
                    >
                      {hasCred ? ui("切换", "Switch") : ui("填入地址", "Fill in address")}
                    </button>
                  )}
                  {!isCurrent && (
                    <button type="button" disabled={busy} onClick={() => onRemove(t.id)}>
                      {ui("移除", "Remove")}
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
          <summary>{ui("添加或连接到新后端", "Add or connect to a new hub")}</summary>
          <fieldset disabled={busy}>
            <input
              aria-label={ui("后端名称", "Hub name")}
              placeholder={ui("后端名称（如 家里 Mac）", "Hub name (e.g. Home Mac)")}
              value={newLabel}
              onChange={(e) => setNewLabel(e.target.value)}
            />
            <input
              aria-label={ui("后端地址", "Hub address")}
              placeholder={ui("后端地址（如 http://127.0.0.1:18781 或 https://...）", "Hub address (e.g. http://127.0.0.1:18781)")}
              value={newUrl}
              onChange={(e) => { setNewUrl(e.target.value); setNewToken(""); }}
            />
            {backendAddressKind(newUrl) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
            <input
              type="password"
              autoComplete="off"
              aria-label={ui("访问令牌", "Access token")}
              placeholder={ui("访问令牌", "Access token")}
              value={newToken}
              onChange={(e) => setNewToken(e.target.value)}
            />
            <button
              type="button"
              className="primary"
              disabled={busy || !newUrl.trim() || !newToken.trim()}
              onClick={() => void connectTo(newLabel, newUrl, newToken, true)}
            >
              {busy ? ui("正在验证…", "Verifying…") : ui("添加并切换", "Add and switch")}
            </button>
          </fieldset>
        </details>

        {err && <output>{err} {ui("当前连接未切换。", "Your current connection is unchanged.")}</output>}
        <div className="row" style={{ marginTop: 12 }}>
          <button type="button" disabled={busy} onClick={onLogout}>
            {ui("断开当前连接并返回登录页", "Disconnect and return to sign-in")}
          </button>
        </div>
      </div>
    </Modal>
  );
}

function CenterInviteConfirmModal({
  s,
  inviteUrl,
  onJoined,
  onClose,
}: {
  s: Session;
  inviteUrl: string;
  onJoined?: () => void;
  onClose: () => void;
}) {
  const [preview, setPreview] = useState<{ display_name: string; base_url: string; issuer_instance_id: string } | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  useEffect(() => {
    let active = true;
    setBusy(true);
    setError("");
    void s.client
      .previewCenterInvite(inviteUrl)
      .then((p) => { if (active) setPreview(p); })
      .catch((err) => { if (active) setError(errorText(err)); })
      .finally(() => { if (active) setBusy(false); });
    return () => { active = false; };
  }, [s, inviteUrl]);

  return (
    <Modal title={ui("加入记忆中心组网", "Join center group")} close={onClose}>
      <div style={{ display: "grid", gap: 10 }}>
        {busy && !preview && <p>{ui("正在核对对方身份…", "Verifying peer identity…")}</p>}
        {error && <p role="alert" className="warn-text">{error}</p>}
        {preview && (
          <>
            <p>
              <small>{ui("加入设备（当前中心）：", "Joining device (current hub): ")}{s.hubName || location.host}</small>
              <br />
              <strong>{ui("对方中心：", "Peer hub: ")}{preview.display_name || ui("对方记忆中心", "Remote center")}</strong>
              <br />
              <small>{ui("地址：", "Address: ")}{preview.base_url}</small>
              <br />
              <small>{ui("实例：", "Instance: ")}{preview.issuer_instance_id}</small>
            </p>
            <small>
              {ui(
                "加入后，两台设备将自动合并并同步记忆、项目、待办和共享设置。录音等原始文件默认保留在原设备。",
                "After joining, both devices will automatically merge and sync memories, projects, todos, and shared settings. Raw recordings stay on their original device by default.",
              )}
            </small>
          </>
        )}
        <div className="row" style={{ margin: 0 }}>
          <button type="button" disabled={busy} onClick={onClose}>
            {ui("取消", "Cancel")}
          </button>
          {preview && (
            <button
              type="button"
              className="primary"
              disabled={busy}
              onClick={async () => {
                setBusy(true);
                setError("");
                try {
                  await s.client.joinCenterGroup({ url: inviteUrl, display_name: s.hubName || "MemoBaton" });
                  onJoined?.();
                  onClose();
                } catch (err) {
                  setError(errorText(err));
                  setBusy(false);
                }
              }}
            >
              {busy ? ui("加入中…", "Joining…") : ui("加入并同步", "Join & sync")}
            </button>
          )}
        </div>
      </div>
    </Modal>
  );
}

function DesktopFirstRunModal({
  s,
  onJoinInvite,
  onComplete,
  onDismiss,
}: {
  s: Session;
  onJoinInvite: (url: string) => void;
  onComplete: () => void;
  onDismiss: () => void;
}) {
  const [view, setView] = useState<"choose" | "join" | "remote">("choose");
  const [inviteInput, setInviteInput] = useState("");
  const [pairInput, setPairInput] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");

  async function pickStandalone() {
    setBusy(true);
    setErr("");
    try {
      await s.client.completeDesktopSetup({ mode: "standalone" });
      onComplete();
    } catch (e) {
      setErr(errorText(e));
    } finally {
      setBusy(false);
    }
  }

  async function submitRemoteOnly() {
    const trimmed = pairInput.trim();
    if (!trimmed) return;
    setBusy(true);
    setErr("");
    try {
      const res = await s.client.completeDesktopSetup({ mode: "remote_only", url: trimmed });
      onComplete();
      const targetUrl = res.launch_url || res.remote_url;
      if (targetUrl) {
        window.location.assign(targetUrl);
      }
    } catch (e) {
      setErr(errorText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title={ui("欢迎使用 MemoBaton", "Welcome to MemoBaton")} close={onDismiss}>
      <div style={{ display: "grid", gap: 10 }}>
        {view === "choose" && (
          <>
            <small>{ui("请选择这台电脑的使用方式（之后随时可在「设备 → 记忆中心组网」或桌面面板调整）。", "Choose how to use this computer (you can change this later in Devices → Center Group or the desktop panel).")}</small>
            <button type="button" className="primary" disabled={busy} onClick={() => { setErr(""); setView("join"); }}>
              {ui("加入已有记忆中心组网（粘贴邀请链接）", "Join an existing center group (paste invite)")}
            </button>
            <button type="button" disabled={busy} onClick={() => void pickStandalone()}>
              {busy ? ui("保存中…", "Saving…") : ui("独立使用本机中心", "Use standalone on this computer")}
            </button>
            <button type="button" disabled={busy} onClick={() => { setErr(""); setView("remote"); }}>
              {ui("仅连接远程记忆中心", "Connect to a remote hub only")}
            </button>
            {err && <small role="alert" className="warn-text">{err}</small>}
          </>
        )}
        {view === "join" && (
          <>
            <label>
              {ui("组网邀请链接（#center-invite=…）", "Center invite link (#center-invite=…)")}
              <input
                type="password"
                autoComplete="off"
                value={inviteInput}
                placeholder="http://…/#center-invite=…"
                onChange={(e) => { setInviteInput(e.target.value); setErr(""); }}
              />
            </label>
            {err && <small role="alert" className="warn-text">{err}</small>}
            <div className="row" style={{ margin: 0 }}>
              <button type="button" disabled={busy} onClick={() => { setErr(""); setView("choose"); }}>
                {ui("返回", "Back")}
              </button>
              <button
                type="button"
                className="primary"
                disabled={busy || !inviteInput.trim()}
                onClick={() => {
                  const trimmed = inviteInput.trim();
                  if (!parseCenterInviteLink(trimmed)) {
                    setErr(ui("组网邀请链接格式无效", "Invalid center invite link"));
                    return;
                  }
                  onJoinInvite(trimmed);
                }}
              >
                {ui("核对并加入", "Verify & join")}
              </button>
            </div>
          </>
        )}
        {view === "remote" && (
          <>
            <small>{ui("粘贴目标远程记忆中心的配对链接，确认后将保存连接并停用本机服务。", "Paste a pairing link for your remote hub. Confirming saves the connection and stops the local server.")}</small>
            <label>
              {ui("远程中心配对链接（#pair=…）", "Remote hub pairing link (#pair=…)")}
              <input
                type="password"
                autoComplete="off"
                value={pairInput}
                placeholder="https://…/#pair=…"
                onChange={(e) => { setPairInput(e.target.value); setErr(""); }}
              />
            </label>
            {err && <small role="alert" className="warn-text">{err}</small>}
            <div className="row" style={{ margin: 0 }}>
              <button type="button" disabled={busy} onClick={() => { setErr(""); setView("choose"); }}>
                {ui("返回", "Back")}
              </button>
              <button
                type="button"
                className="primary"
                disabled={busy || !pairInput.trim()}
                onClick={() => void submitRemoteOnly()}
              >
                {busy ? ui("连接中…", "Connecting…") : ui("连接并停用本机服务", "Connect & stop local server")}
              </button>
            </div>
          </>
        )}
      </div>
    </Modal>
  );
}

function Workspace({
  s,
  savedTargets,
  pendingCenterInvite,
  clearPendingCenterInvite,
  onSwitchTarget,
  onRemoveSaved,
  exit,
}: {
  s: Session;
  savedTargets: SavedTargetProfile[];
  pendingCenterInvite?: string;
  clearPendingCenterInvite?: () => void;
  onSwitchTarget: (next: Session, token: string, persistToken?: boolean) => Promise<void>;
  onRemoveSaved: (id: string) => void;
  exit: () => void;
}) {
  useHubName(s);
  const [switcherOpen, setSwitcherOpen] = useState(false);
  const [showFirstRun, setShowFirstRun] = useState(false);
  const [localInvite, setLocalInvite] = useState("");
  useEffect(() => {
    if (!s.canListTokens || pendingCenterInvite) return;
    try {
      if (sessionStorage.getItem("memobaton.pending_agent_setup")) return;
    } catch {
      return;
    }
    let alive = true;
    void s.client
      .getCentersStatus()
      .then((cs) => {
        if (!alive || !cs) return;
        if (cs.desktop_host_managed === true && cs.desktop_setup_completed === false && !cs.joined) {
          setShowFirstRun(true);
        }
      })
      .catch(() => {});
    return () => { alive = false; };
  }, [s, pendingCenterInvite]);
  function canResume() {
    // Another tab may have switched hubs or signed out since this tab connected.
    const first = loadSavedTargets()[0];
    const token = s.credentials.get(s.target.id);
    return !!token && first?.url === s.target.baseUrl && first.instanceId === s.target.instanceId
      && targetCredentialStore.get(first.url) === token;
  }
  return (
    <>
      <Suspense
        fallback={
          <p className="empty" role="status">
            {ui("正在打开记忆中心…", "Opening your memory hub…")}
          </p>
        }
      >
        <RuleUpdates key={s.viewId} s={s}>
          <CanResume.Provider value={canResume}>
            <Desktop s={s} switchTarget={() => setSwitcherOpen(true)} />
          </CanResume.Provider>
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
      {(pendingCenterInvite || localInvite) && (
        <div className="legacy">
          <CenterInviteConfirmModal
            s={s}
            inviteUrl={pendingCenterInvite || localInvite}
            onJoined={() => setShowFirstRun(false)}
            onClose={() => {
              if (pendingCenterInvite && clearPendingCenterInvite) clearPendingCenterInvite();
              setLocalInvite("");
            }}
          />
        </div>
      )}
      {showFirstRun && !pendingCenterInvite && !localInvite && !switcherOpen && (
        <div className="legacy">
          <DesktopFirstRunModal
            s={s}
            onJoinInvite={(url) => {
              setLocalInvite(url);
            }}
            onComplete={() => setShowFirstRun(false)}
            onDismiss={() => setShowFirstRun(false)}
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
  ? <p role="alert">{ui("授权链接无效，请从客户端重新连接。", "Invalid authorization link. Reconnect from the client.")}</p>
  : <App />);
