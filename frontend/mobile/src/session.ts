import { DisplayError } from "./displayError.ts";
import { language, ui } from "../../shared/src/ui.ts";
import {
  ApiError,
  backendAddressKind,
  BrowserStorageCredentialStore,
  FetchRequestAdapter,
  MemoBatonClient,
  parsePairingLink,
  type BackendTarget,
  type RequestAdapter,
} from "./sdk/index.ts";
import { advertised } from "../../shared/ui/domain";
import { Snapshots } from "../../shared/ui/snapshots";
import { Session } from "../../shared/ui/session";
import { NativeProxyRequestAdapter, readyTunnel } from "./bridge/nativeBridge.ts";
import type { MobileAppController } from "./state/appController.ts";

export type Identity = {
  hub_name?: string | null;
  source: string;
  scopes: string[];
  allowed_tools: string[];
  allowed_sources?: string[];
  projects?: unknown[];
};
const store = new BrowserStorageCredentialStore({ keyPrefix: "memobaton.mobile.session." });
// Only confirmed device grants survive a tab. Manually entered tokens stay tab-local.
export function rememberPair(base: string, instance: string, token: string) {
  const key = JSON.stringify([base, instance]);
  store.set(key, token, { remember: true });
  if (store.get(key) !== token) throw new DisplayError(ui("无法保存配对，请在中心移除此设备并允许浏览器存储后重试", "Cannot save pairing. Remove this device from the hub and enable browser storage before retrying."));
}
export function apiBase(url: URL) {
  const prefix = url.pathname.match(/^(.*)\/mobile(?:\/index\.html)?\/?$/)?.[1] || "";
  return url.origin + prefix;
}
export function pairing(raw: string, base: string, native: boolean) {
  const embedded = raw.startsWith("#pair_url=") ? new URLSearchParams(raw.slice(1)).get("pair_url") : null;
  const link = parsePairingLink(embedded || raw, native ? undefined : base);
  if (!link) throw new DisplayError(ui("请粘贴完整的一次性链接", "Paste the full one-time link"));
  if (!native && link.baseUrl !== base) throw new DisplayError(ui("请在目标记忆中心的网页中打开配对链接", "Open this link on the destination hub’s website"));
  if (!backendAddressKind(link.baseUrl)) throw new DisplayError(ui("公网配对请使用 HTTPS，HTTP 仅支持本机和可信局域网 IP", "Use HTTPS for public pairing. HTTP requires a local or trusted LAN IP."));
  return link;
}
export function permissions(id: Identity) {
  // Token enumeration, voiceprint review, device and plugin changes are owner-only.
  const admin = id.scopes.includes("owner") || id.scopes.includes("admin");
  const canRecord = admin || id.scopes.includes("transcript:write");
  const restricted =
    !admin &&
    canRecord &&
    !id.scopes.some((x) => x.startsWith("memory:") || x.startsWith("commitments:") || x.startsWith("project:") || x.startsWith("activity:") || x.startsWith("profile:"));
  return { admin, canRecord, restricted };
}
export function browserAdapter() {
  return new FetchRequestAdapter({
    fetchImpl: (input, init) =>
      fetch(input, {
        ...init,
        mode: "same-origin",
        redirect: "error",
        cache: "no-store",
        credentials: "omit",
      }).catch((error) => {
        if (error instanceof TypeError && !init?.signal?.aborted)
          throw new ApiError(0, { code: "network_error", retry: true });
        throw error;
      }),
  });
}
// A session owns one immutable connection. An old editor can never write to the next target.
export class MobileSession extends Session {
  override readonly mobile = true;
  override readonly client: MemoBatonClient;
  identity!: Identity;
  // The recorder dialog and the page behind it share one read even on loopback.
  private readonly localVoice = new Snapshots();
  get voiceSnapshots() {
    return this.remoteSnapshots ?? this.localVoice;
  }
  closed = false;
  device?: MobileAppController["device"];
  private browserToken = "";
  constructor(
    label: string,
    base: string,
    adapter: RequestAdapter,
    expired: () => void,
    target?: BackendTarget,
  ) {
    super(label, base);
    this.expired = expired;
    if (target) Object.assign(this.target, target);
    this.client = new MemoBatonClient({
      langProvider: () => language,
      target: this.target,
      credentialStore: this.credentials,
      requestAdapter: {
        request: async (input) => {
          if (this.closed) throw Error("session_closed");
          const path = input.path.split("?")[0];
          if (this.identity && input.method === "GET") {
            const ownerOnly = ["/api/admin/llm", "/api/admin/transcription/failures"];
            if (
              (!permissions(this.identity).admin && ownerOnly.includes(path)) ||
              (path === "/api/todos" && !this.identity.allowed_tools.includes("list_todos")) ||
              (path === "/api/projects" && !this.identity.allowed_tools.includes("list_project_history"))
            )
              throw new ApiError(403, { code: "forbidden" });
          }
          const res = await adapter.request(input);
          if (
            !this.closed &&
            res.status === 409 &&
            res.headers.get("X-MemoBaton-Error") === "instance_mismatch"
          )
            expired();
          return res;
        },
      },
      onUnauthorized: () => {
        if (!this.closed) expired();
      },
    });
  }
  override async network(signal?: AbortSignal) {
    let core = await super.network(signal);
    if (this.target.mode === "local" && this.device?.network) {
      const host = this.device.network(this.target.instanceId!);
      const urls =
        host.lan_enabled && host.lan_state === "running"
          ? host.lan_urls.filter((url) => backendAddressKind(url) === "lan-http")
          : [];
      const tunnel = readyTunnel(host);
      this.tailscale = {};
      if (tunnel) {
        urls.unshift(tunnel.origin);
        const key = tunnel.mode === "serve" ? "privateAddress" : "funnelAddress";
        this.tailscale[key] = tunnel.origin + "/mcp";
      }
      // Native LAN and tsnet URLs are transient. Keep independent HTTPS proxies, including path prefixes.
      const custom = this.addresses.filter(url => backendAddressKind(url) === "https" &&
        !new URL(url).hostname.endsWith(".ts.net"));
      this.addresses = host.available ? advertised([...urls, ...custom]) : [];
      core = { ...core, external_access: this.addresses.length > 0 };
    }
    return core;
  }
  hasSameAccess(other: Identity) {
    return this.matchesGrant(other);
  }
  updateCapabilities(other: Identity) {
    const changed = JSON.stringify(this.identity.allowed_tools) !== JSON.stringify(other.allowed_tools);
    this.setHubName(other.hub_name);
    this.identity = other;
    if (changed) {
      this.voiceSnapshots.invalidate(true);
      this.client.invalidateTargetCache(this.target.id);
    }
    return changed;
  }
  async identify(signal?: AbortSignal) {
    const before = this.hubName;
    const id = await this.client.context<Identity>("get_my_permissions", { lang: language }, signal);
    if (!id.source || !Array.isArray(id.scopes) || !Array.isArray(id.allowed_tools))
      throw new DisplayError(ui("身份验证失败", "Authentication failed"));
    if (before !== this.hubName) id.hub_name = this.hubName;
    return id;
  }
  async open(controller: MobileAppController | null, token?: string, expected?: string) {
    if (!backendAddressKind(this.target.baseUrl))
      throw new DisplayError(ui("公网访问请使用 HTTPS，HTTP 仅支持本机和可信局域网 IP", "Use HTTPS for public access. HTTP requires a local or trusted LAN IP."));
    this.device = controller?.device;
    const native = controller !== null;
    const instance = (await this.client.getInstance()).instance_id;
    if (!instance || (expected && expected !== instance)) throw new DisplayError(ui("实例已变化，请重新配对", "Hub changed. Pair again."));
    const t = this.target;
    t.instanceId = instance;
    if (!native) t.id = t.credentialRef = JSON.stringify([t.baseUrl, instance]);
    const key = t.credentialRef || t.id;
    const value = native ? controller.device.credentials.get(key) : (token ?? store.get(key));
    if (!native) this.browserToken = value;
    this.credentials.set(key, value);
    this.client.switchTarget(t);
    try {
      this.identity = await this.identify();
      this.client.bindAccess(this.identity);
      this.startSnapshots(this.identity);
      if (!this.remoteSnapshots) this.client.onDataWrite = () => this.localVoice.invalidate();
      this.setHubName(this.identity.hub_name);
    } catch (e) {
      if (!native && e instanceof ApiError && e.status === 401) this.forget();
      throw e;
    }
    this.preferenceKey = JSON.stringify([instance, this.identity.source]);

    return this;
  }
  remember() {
    const value = this.credentials.get(this.target.id);
    if (value) store.set(this.target.id, value, { remember: false });
  }
  forget() {
    if (this.browserToken && store.get(this.target.id) === this.browserToken) store.clear(this.target.id);
  }
  override close() {
    this.closed = true;
    this.localVoice.close();
    super.close();
  }
}
export const localHubLabel = ui("本地记忆中心", "Local memory hub");

export function createSession(controller: MobileAppController | null, expired: () => void) {
  const t = controller?.getSnapshot().activeTarget;
  const base = t?.baseUrl || apiBase(new URL(location.href));
  const local = t ? t.mode === "local" : backendAddressKind(base) === "loopback";
  const label = local ? localHubLabel : ui("远程 · ", "Remote · ") + new URL(base).host;
  return new MobileSession(
    label,
    base,
    controller
      ? new NativeProxyRequestAdapter({
          device: controller.device,
          kind: "android_webview",
          bridgeVersion: controller.getSnapshot().bridgeVersion,
        })
      : browserAdapter(),
    expired,
    t,
  );
}
