import { DisplayError } from "../displayError.ts";
import { ui } from "../../../shared/src/ui.ts";
import {
  ApiError,
  assertSameTargetOrigin,
  backendAddressKind,
  type BackendTarget,
  type BackendTargetMode,
  type CredentialStore,
  type RequestAdapter,
  type RequestAdapterInput,
  type RequestAdapterResponse,
  type StorageLike,
} from "../sdk/index.ts";

export type MicPermissionState = "granted" | "denied" | "prompt" | "unknown";
export type NativeRecorderStatus = "idle" | "recording" | "paused" | "interrupted";
export type LocalRuntimeChoice = "rust";

export interface PersistedTargetsConfig {
  activeTargetId: string;
  targets: BackendTarget[];
}

export interface PendingRecording {
  handle: string;
  time: number;
  target?: string;
  group: number;
  current: boolean;
  busy: boolean;
}

export interface NativeRecorderState {
  status: NativeRecorderStatus;
  silenced?: boolean;
  elapsedSeconds: number;
  evictedClips?: number;
  diskEvictions?: number;
  uploadedClips?: number;
  queuedClips: number;
  uploading?: number;
  queuedForCurrent?: number;
  queuedByTarget?: Record<string, number>;
  retryState?: string;
  queuedBytes: number;
  queuedDurationSeconds?: number;
  maxQueueDurationSeconds?: number;
  boundTargetId: string | null;
  boundTargetUrl: string | null;
  lastError: string | null;
  lowPower: boolean;
  batteryPct: number | null;
}

export interface LocalHostStatus {
  available: boolean;
  running: boolean;
  url: string | null;
  runtime: "rust" | "mock" | "none";
  preferredRuntime: LocalRuntimeChoice;
  rustBinaryAvailable: boolean;
  localAuthReady: boolean;
  instanceId: string | null;
  lastError: string | null;
}

export interface NativeProxyRequest {
  signal?: AbortSignal;
  boundBaseUrl: string;
  path: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string;
  bodyBase64?: string;
}

export interface NativeProxyResponse {
  status: number;
  headers: Record<string, string>;
  body: string;
  bodyBase64?: boolean;
  error?: string;
}

export function mobileTargetRuntime(mode: BackendTargetMode, runtime?: BackendTarget["runtime"]) {
  return mode === "local" || runtime === "rust" ? "rust" : "remote";
}

export interface SetActiveTargetMeta {
  targetId?: string;
  runtime?: LocalRuntimeChoice | "remote";
  instanceId?: string | null;
}

export type SampleAction = "start" | "stop" | "play" | "discard" | "upload" | "status";
export interface SampleState {
  state: "idle" | "recording" | "ready" | "playing" | "uploading" | "submitted" | "error";
  elapsed_ms: number;
  error?: string;
  pending_id?: string;
}

export type NetworkAction = "lan_on" | "lan_off" | "serve" | "funnel" | "off" | "login" | "refresh";
export interface HostNetwork {
  available: boolean;
  instance_id: string;
  lan_enabled: boolean;
  lan_state: "off" | "starting" | "running" | "error" | "stopping";
  lan_urls: string[];
  lan_error: string;
  tailscale_mode: "off" | "serve" | "funnel";
  tailscale_state: HostNetwork["lan_state"] | "needs_login";
  tailscale_url: string;
  tailscale_error: string;
  can_login: boolean;
  error?: string;
}

// The host reports running only after certificate and local hub verification.
// Serve and Funnel can use the exact same origin, so always keep the mode.
export function readyTunnel(host: HostNetwork) {
  const mode = host.tailscale_mode;
  if (!host.available || host.error || host.can_login || host.tailscale_error ||
      host.tailscale_state !== "running" || (mode !== "serve" && mode !== "funnel") ||
      !host.tailscale_url || backendAddressKind(host.tailscale_url) !== "https") return;
  return { mode, origin: new URL(host.tailscale_url).origin };
}

export interface AppUpdateState {
  status: string;
  current_version: string;
  current_version_code: number;
  available_version?: string;
  available_version_code?: number;
  size_bytes?: number;
  download_bytes?: number;
  requires_restart?: boolean;
  waiting_recording_stop?: boolean;
  configured?: boolean;
  error?: string;
}

export interface NativeBridge {
  readonly kind: "android_webview" | "browser_mock";
  readonly bridgeVersion: string;
  readonly device: {
    network?(instance: string, action?: NetworkAction): HostNetwork;
    scanPairing?(): void;
    voiceSample?(action: SampleAction, targetId: string, instanceId: string): SampleState;
    appUpdates?: {
      getState(): AppUpdateState;
      check(): void;
      install(): void;
    };
    recorder: {
      start(): Promise<NativeRecorderState>;
      pause(): Promise<NativeRecorderState>;
      resume(): Promise<NativeRecorderState>;
      stop(): Promise<NativeRecorderState>;
      getState(): Promise<NativeRecorderState>;
      pendingRecordings?(): PendingRecording[] | null;
      discardPendingRecording?(handle: string): boolean;
      triggerQueueDrain?(): Promise<NativeRecorderState>;
    };
    permissions: {
      checkMic(): Promise<MicPermissionState>;
      requestMic(): Promise<MicPermissionState>;
    };
    backend: {
      getLocalHostStatus(): Promise<LocalHostStatus>;
      startLocalHost(): Promise<LocalHostStatus>;
      stopLocalHost(): Promise<LocalHostStatus>;
      setLocalRuntime?(runtime: LocalRuntimeChoice): Promise<LocalHostStatus>;
      setActiveTarget?(
        mode: "local" | "remote",
        baseUrl: string,
        token: string,
        meta?: SetActiveTargetMeta,
      ): Promise<void>;
    };
    storage?: {
      loadTargets(): Promise<PersistedTargetsConfig | null>;
      saveTargets(cfg: PersistedTargetsConfig): Promise<void>;
    };
    credentials: CredentialStore;
    request?(req: NativeProxyRequest): Promise<NativeProxyResponse>;
  };
}

export interface MemoBatonAndroidObject {
  getSystemLanguage?: () => string;
  openBackgroundSettings?: (page: "app" | "battery") => void;
  setStatusBarColor?: (color: string) => void;
  getState?: () => string;
  getLocalConsoleToken?: () => string;
  refreshLocalConsoleToken?: () => string;
  getNetworkState?: () => string;
  setNetwork?: (action: string, instance: string) => string;
  scanPairing?: () => void;
  voiceSample?: (action: string, targetId: string, instanceId: string) => string;
  getAppUpdateState?: () => string;
  checkAppUpdate?: () => void;
  installAppUpdate?: () => void;
  startRecording?: () => string;
  pauseRecording?: () => string;
  resumeRecording?: () => string;
  stopRecording?: () => string;
  pendingRecordings?: () => string;
  discardPendingRecording?: (handle: string) => boolean;
  triggerQueueDrain?: () => string;
  checkMicPermission?: () => string;
  requestMicPermission?: () => string;
  startLocalHost?: () => string;
  stopLocalHost?: () => string;
  setLocalRuntime?: (runtime: string) => string;
  setActiveTarget?: (mode: string, baseUrl: string, token: string) => string;
  setActiveTargetV2?: (
    targetId: string,
    mode: string,
    runtime: string,
    baseUrl: string,
    instanceId: string,
    token: string,
  ) => string;
  loadTargetsConfig?: () => string;
  saveTargetsConfig?: (configJson: string) => string;
  getTargetToken?: (targetId: string) => string;
  setTargetToken?: (targetId: string, token: string) => string;
  clearTargetToken?: (targetId: string) => string;
  proxyRequestAsync?: (id: string, requestJson: string) => void;
  proxyRequest?: (requestJson: string) => string;
}

export type LegacyMemophinAndroidObject = MemoBatonAndroidObject;

export type AndroidBridgeWindowLike = {
  memobatonAndroid?: MemoBatonAndroidObject;
  memophinAndroid?: MemoBatonAndroidObject;
};

interface ParsedLegacyState {
  mode?: string;
  active_target?: string;
  active_target_id?: string;
  instance_id?: string;
  local_auth_ready?: boolean;
  loopback_url?: string;
  backend?: string;
  recording_state?: string;
  recording_elapsed_ms?: number;
  recording_silenced?: boolean;
  recording_evicted?: number;
  recording_disk_evicted?: number;
  recording_target_id?: string;
  recording_target_url?: string;
  recording_clips?: number;
  recording_queued?: number;
  recording_queue_count?: number;
  recording_queue_targets?: Record<string, number>;
  recording_uploading?: number;
  recording_queue_current?: number;
  recording_retry?: string;
  recording_queue_bytes?: number;
  recording_queue_duration_seconds?: number;
  recording_queue_max_duration_seconds?: number;
  recording_error?: string;
  low_power?: boolean;
  battery_pct?: number;
  local_host_running?: boolean;
  local_host_runtime?: string;
  local_host_error?: string;
  rust_server_available?: boolean;
}

export function sanitizeTargetsConfigForPersistence(
  cfg: PersistedTargetsConfig,
): PersistedTargetsConfig {
  const targets: BackendTarget[] = cfg.targets
    .filter((t) => Boolean(t && typeof t.id === "string" && t.id.trim()))
    .map((t) => {
      const mode: BackendTargetMode = t.mode === "remote" ? "remote" : "local";
      const runtime = mobileTargetRuntime(mode, t.runtime);
      return {
        id: t.id.trim(),
        mode,
        runtime,
        baseUrl: typeof t.baseUrl === "string" ? t.baseUrl.trim().replace(/\/+$/, "") : "",
        label: typeof t.label === "string" && t.label.trim() ? t.label.trim() : t.id.trim(),
        credentialRef:
          typeof t.credentialRef === "string" && t.credentialRef.trim()
            ? t.credentialRef.trim()
            : t.id.trim(),
        instanceId:
          typeof t.instanceId === "string" && t.instanceId.trim() ? t.instanceId.trim() : null,
        capabilitiesVersion:
          typeof t.capabilitiesVersion === "string" ? t.capabilitiesVersion : null,
        status:
          t.status === "idle" ||
          t.status === "connecting" ||
          t.status === "online" ||
          t.status === "offline" ||
          t.status === "unauthorized"
            ? t.status
            : "idle",
      };
    });
  return {
    activeTargetId:
      typeof cfg.activeTargetId === "string" ? cfg.activeTargetId.trim() : targets[0]?.id ?? "",
    targets,
  };
}

export function parsePersistedTargetsConfig(
  raw: string | null | undefined,
): PersistedTargetsConfig | null {
  if (!raw || typeof raw !== "string") return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const obj = parsed as Partial<PersistedTargetsConfig>;
    if (!Array.isArray(obj.targets) || obj.targets.length === 0) return null;
    const sanitized = sanitizeTargetsConfigForPersistence({
      activeTargetId: typeof obj.activeTargetId === "string" ? obj.activeTargetId : "",
      targets: obj.targets as BackendTarget[],
    });
    return sanitized.targets.length > 0 ? sanitized : null;
  } catch {
    return null;
  }
}

function parseLegacyState(raw: string | undefined | null): ParsedLegacyState | null {
  if (!raw || typeof raw !== "string") return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    return parsed as ParsedLegacyState;
  } catch {
    return null;
  }
}

function mapLegacyRecorderStatus(raw: string | undefined): NativeRecorderStatus {
  if (raw === "recording" || raw === "paused" || raw === "interrupted") return raw;
  return "idle";
}

function mapPermission(raw: string | undefined): MicPermissionState {
  if (raw === "granted" || raw === "denied" || raw === "prompt") return raw;
  return "unknown";
}

function bytesToBase64(bytes: Uint8Array): string {
  if (typeof Buffer !== "undefined") {
    return Buffer.from(bytes).toString("base64");
  }
  let binary = "";
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]);
  }
  return btoa(binary);
}

function base64ToBytes(encoded: string): Uint8Array {
  if (!encoded) return new Uint8Array(0);
  if (typeof Buffer !== "undefined") {
    return new Uint8Array(Buffer.from(encoded, "base64"));
  }
  const binary = atob(encoded);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    out[i] = binary.charCodeAt(i);
  }
  return out;
}

async function encodeRequestBody(
  body: RequestAdapterInput["body"],
): Promise<{ body?: string; bodyBase64?: string }> {
  if (body === null || body === undefined) return {};
  if (typeof body === "string") return { body };
  if (body instanceof Uint8Array) {
    return { bodyBase64: bytesToBase64(body) };
  }
  if (body instanceof ArrayBuffer) {
    return { bodyBase64: bytesToBase64(new Uint8Array(body)) };
  }
  if (typeof Blob !== "undefined" && body instanceof Blob) {
    const buf = await body.arrayBuffer();
    return { bodyBase64: bytesToBase64(new Uint8Array(buf)) };
  }
  return { body: String(body) };
}

/**
 * RequestAdapter that routes MemoBaton client calls through the origin-restricted
 * NativeBridge proxy when running inside Android WebView, avoiding CORS and
 * mixed-content issues between `https://memobaton-mobile.local/` and HTTP backends.
 */
export class NativeProxyRequestAdapter implements RequestAdapter {
  private readonly bridge: NativeBridge;

  constructor(bridge: NativeBridge) {
    this.bridge = bridge;
  }

  async request(input: RequestAdapterInput): Promise<RequestAdapterResponse> {
    if (!this.bridge.device.request) {
      throw new Error("native_proxy_unavailable");
    }
    const baseUrl = input.baseUrl ?? "";
    // Strictly validate origin before crossing the JS-to-Native boundary.
    assertSameTargetOrigin(baseUrl, input.path);

    if (input.signal?.aborted) {
      const err = new Error("Aborted");
      err.name = "AbortError";
      throw err;
    }

    const encodedBody = await encodeRequestBody(input.body);
    const proxyRes = await this.bridge.device.request({
      signal: input.signal,
      boundBaseUrl: baseUrl,
      path: input.path,
      method: input.method,
      headers: input.headers,
      body: encodedBody.body,
      bodyBase64: encodedBody.bodyBase64,
    });

    const headers = new Headers();
    if (proxyRes.headers && typeof proxyRes.headers === "object") {
      for (const [k, v] of Object.entries(proxyRes.headers)) {
        if (typeof v === "string") {
          try {
            headers.set(k, v);
          } catch {
            // Skip invalid header names returned by native layer.
          }
        }
      }
    }

    const rawBody = typeof proxyRes.body === "string" ? proxyRes.body : "";
    const isBinary = proxyRes.bodyBase64 === true;
    const status = typeof proxyRes.status === "number" ? proxyRes.status : 0;
    if (status === 0) {
      if (proxyRes.error === "network_error" || proxyRes.error === "no_target_configured")
        throw new ApiError(0, { code: proxyRes.error, retry: true });
      throw new Error(proxyRes.error || rawBody || ui("无法连接到目标后端", "Cannot reach the server"));
    }

    const contentType = headers.get("content-type") ?? (isBinary ? "application/octet-stream" : "text/plain");
    const decodedBytes = isBinary ? base64ToBytes(rawBody) : null;

    return {
      ok: status >= 200 && status < 300,
      status,
      headers,
      async json() {
        const text = decodedBytes ? new TextDecoder().decode(decodedBytes) : rawBody;
        return text ? JSON.parse(text) : null;
      },
      async text() {
        return decodedBytes ? new TextDecoder().decode(decodedBytes) : rawBody;
      },
      async blob() {
        if (decodedBytes) {
          const copy = new Uint8Array(decodedBytes.byteLength);
          copy.set(decodedBytes);
          return new Blob([copy], { type: contentType });
        }
        return new Blob([rawBody], { type: contentType });
      },
      body: null,
    };
  }
}

// Each native response belongs to a single document and request. Dropping the
// listener on cancellation prevents late callbacks from reaching a new session.
function requestInBackground(
  raw: MemoBatonAndroidObject,
  payload: string,
  signal?: AbortSignal,
): Promise<NativeProxyResponse> {
  return new Promise((resolve, reject) => {
    const id = Array.from(crypto.getRandomValues(new Uint32Array(4))).join("-");
    const cleanup = () => {
      clearTimeout(timer);
      window.removeEventListener("memobaton:proxy", onResponse);
      signal?.removeEventListener("abort", onAbort);
    };
    const onAbort = () => {
      cleanup();
      reject(new DOMException("Aborted", "AbortError"));
    };
    const onResponse = (event: Event) => {
      const detail = (event as CustomEvent).detail;
      if (detail?.id !== id) return;
      cleanup();
      resolve(parseProxyResponse(detail.result));
    };
    const timer = setTimeout(() => {
      cleanup();
      reject(new Error(ui("后端响应超时，请刷新确认操作结果", "Server timed out. Refresh to check the result.")));
    }, 60000);
    if (signal?.aborted) return onAbort();
    window.addEventListener("memobaton:proxy", onResponse);
    signal?.addEventListener("abort", onAbort, { once: true });
    try {
      raw.proxyRequestAsync?.(id, payload);
    } catch (error) {
      cleanup();
      reject(error);
    }
  });
}

function parseProxyResponse(raw: string | undefined | null): NativeProxyResponse {
  if (!raw || typeof raw !== "string") {
    return { status: 0, headers: {}, body: "", error: "empty_proxy_response" };
  }
  try {
    const parsed = JSON.parse(raw) as Partial<NativeProxyResponse>;
    const headers: Record<string, string> = {};
    if (parsed.headers && typeof parsed.headers === "object" && !Array.isArray(parsed.headers)) {
      for (const [k, v] of Object.entries(parsed.headers)) {
        if (typeof v === "string") headers[k] = v;
      }
    }
    return {
      status: typeof parsed.status === "number" ? parsed.status : 0,
      headers,
      body: typeof parsed.body === "string" ? parsed.body : "",
      bodyBase64: parsed.bodyBase64 === true ? true : undefined,
      error: typeof parsed.error === "string" ? parsed.error : undefined,
    };
  } catch {
    return { status: 0, headers: {}, body: "", error: "invalid_proxy_response" };
  }
}

/**
 * Restricted bridge adapting `window.memobatonAndroid` (or legacy `window.memophinAndroid`)
 * for local-device-only operations and origin-restricted HTTP proxying to the currently selected backend target.
 */
export class AndroidWebViewBridge implements NativeBridge {
  readonly kind = "android_webview" as const;
  readonly bridgeVersion = "1.2.0";
  private readonly raw: MemoBatonAndroidObject;
  private localFallbackToken = new Map<string, string>();
  readonly device: NativeBridge["device"];

  constructor(raw: MemoBatonAndroidObject) {
    this.raw = raw;
    this.device = {
      network: raw.getNetworkState && raw.setNetwork ? (instance, action) => {
        if (!instance) throw new DisplayError(ui("本机中心尚未验证", "Local hub not verified"));
        const result: HostNetwork = JSON.parse(action ? raw.setNetwork!(action, instance) : raw.getNetworkState!());
        if (result.instance_id !== instance || !Array.isArray(result.lan_urls))
          throw new DisplayError(ui("本机中心已变化，请重新连接", "Local hub changed. Reconnect."));
        return result;
      } : undefined,
      scanPairing: typeof raw.scanPairing === "function" ? () => raw.scanPairing!() : undefined,
      voiceSample: typeof raw.voiceSample === "function" ? (action, targetId, instanceId) => {
        if (!targetId || !instanceId) throw new DisplayError(ui("未验证声纹目标", "Voiceprint destination not verified"));
        // Audio never crosses the JS bridge. The host pins credentials, destination and receipt.
        const result = JSON.parse(raw.voiceSample!(action, targetId, instanceId)) as SampleState;
        if (!["idle", "recording", "ready", "playing", "uploading", "submitted", "error"].includes(result.state)
            || !Number.isFinite(result.elapsed_ms) || result.elapsed_ms < 0
            || (result.state === "submitted" && !result.pending_id?.trim())) {
          throw new DisplayError(ui("无法验证声纹状态", "Cannot verify voiceprint status"));
        }
        return result;
      } : undefined,
      appUpdates: typeof raw.getAppUpdateState === "function" && typeof raw.checkAppUpdate === "function" && typeof raw.installAppUpdate === "function"
        ? {
            getState: () => JSON.parse(raw.getAppUpdateState!()) as AppUpdateState,
            check: () => raw.checkAppUpdate!(),
            install: () => raw.installAppUpdate!(),
          }
        : undefined,
      recorder: {
        start: async () => {
          this.raw.startRecording?.();
          return this.readRecorderState();
        },
        pause: async () => {
          this.raw.pauseRecording?.();
          return this.readRecorderState();
        },
        resume: async () => {
          this.raw.resumeRecording?.();
          return this.readRecorderState();
        },
        stop: async () => {
          this.raw.stopRecording?.();
          return this.readRecorderState();
        },
        getState: async () => this.readRecorderState(),
        pendingRecordings: this.raw.pendingRecordings && (() => {
          const entries = JSON.parse(this.raw.pendingRecordings?.() || "null");
          return Array.isArray(entries) ? entries : null;
        }),
        discardPendingRecording: this.raw.discardPendingRecording &&
          ((handle) => !!handle && this.raw.discardPendingRecording?.(handle) === true),
        triggerQueueDrain: async () => {
          const next = this.raw.triggerQueueDrain?.();
          if (next) return this.readRecorderStateFromRaw(next);
          return this.readRecorderState();
        },
      },
      permissions: {
        checkMic: async () => mapPermission(this.raw.checkMicPermission?.()),
        requestMic: async () => {
          const state = this.raw.requestMicPermission?.();
          if (state !== "pending") return mapPermission(state);
          return new Promise<MicPermissionState>((resolve) => {
            const finish = (value: MicPermissionState) => {
              clearTimeout(timeout);
              window.removeEventListener("memobaton:native-state", onResult);
              resolve(value);
            };
            const onResult = (e: Event) => {
              if ((e as CustomEvent).detail?.reason === "permission") {
                finish(mapPermission(this.raw.checkMicPermission?.()));
              }
            };
            const timeout = window.setTimeout(() => finish("unknown"), 60000);
            window.addEventListener("memobaton:native-state", onResult);
          });
        },
      },
      backend: {
        getLocalHostStatus: async () => this.readLocalHostStatus(),
        startLocalHost: async () => {
          const next = this.raw.startLocalHost?.();
          return this.readLocalHostStatus(next);
        },
        stopLocalHost: async () => {
          const next = this.raw.stopLocalHost?.();
          return this.readLocalHostStatus(next);
        },
        setLocalRuntime: async (runtime: LocalRuntimeChoice) => {
          const next = this.raw.setLocalRuntime?.(runtime);
          return this.readLocalHostStatus(next);
        },
        setActiveTarget: async (
          mode: "local" | "remote",
          baseUrl: string,
          token: string,
          meta?: SetActiveTargetMeta,
        ) => {
          if (typeof this.raw.setActiveTargetV2 === "function") {
            const targetId = meta?.targetId ?? (mode === "local" ? "local-rust" : "remote");
            const runtime = mobileTargetRuntime(mode, meta?.runtime);
            const instanceId = meta?.instanceId ?? "";
            this.raw.setActiveTargetV2(targetId, mode, runtime, baseUrl, instanceId, token);
            return;
          }
          this.raw.setActiveTarget?.(mode, baseUrl, token);
        },
      },
      storage: {
        loadTargets: async () => parsePersistedTargetsConfig(this.raw.loadTargetsConfig?.()),
        saveTargets: async (cfg: PersistedTargetsConfig) => {
          if (typeof this.raw.saveTargetsConfig !== "function") return;
          const sanitized = sanitizeTargetsConfigForPersistence(cfg);
          if (!this.raw.saveTargetsConfig(JSON.stringify(sanitized))) {
            throw new DisplayError(ui("无法保存连接目标，请检查设备存储空间", "Cannot save connections. Check device storage."));
          }
        },
      },
      credentials: {
        get: (targetId: string) => {
          if (typeof this.raw.getTargetToken === "function") {
            return (this.raw.getTargetToken(targetId) ?? "").trim();
          }
          const stored = this.localFallbackToken.get(targetId) ?? "";
          if (stored) return stored;
          if (targetId === "local" || targetId === "local-rust") {
            const tok = this.raw.getLocalConsoleToken?.() ?? "";
            if (tok.trim()) return tok.trim();
          }
          return "";
        },
        set: (targetId: string, token: string) => {
          const trimmed = token.trim();
          if (!trimmed) {
            this.device.credentials.clear(targetId);
            return;
          }
          if (typeof this.raw.setTargetToken === "function") {
            this.localFallbackToken.delete(targetId);
            if (this.raw.setTargetToken(targetId, trimmed) !== "ok") {
              throw new DisplayError(ui("设备未能安全保存此中心的凭据，请检查连接和设备安全存储", "Cannot save hub credentials securely. Check the connection and secure storage."));
            }
            return;
          }
          this.localFallbackToken.set(targetId, trimmed);
        },
        clear: (targetId: string) => {
          this.localFallbackToken.delete(targetId);
          if (typeof this.raw.clearTargetToken === "function") {
            this.raw.clearTargetToken(targetId);
            return;
          }
          if (typeof this.raw.setTargetToken === "function") {
            this.raw.setTargetToken(targetId, "");
          }
        },
      },
      request: async (req: NativeProxyRequest) => {
        // Strictly validate that the proxied path stays within the bound target origin.
        const url = assertSameTargetOrigin(req.boundBaseUrl, req.path);
        if (this.raw.proxyRequestAsync || this.raw.proxyRequest) {
          const payload = JSON.stringify({
            url,
            boundBaseUrl: req.boundBaseUrl,
            path: req.path,
            method: req.method ?? "GET",
            headers: req.headers ?? {},
            body: req.body,
            bodyBase64: req.bodyBase64,
          });
          if (this.raw.proxyRequestAsync) {
            return requestInBackground(this.raw, payload, req.signal);
          }
          return parseProxyResponse(this.raw.proxyRequest?.(payload));
        }

        throw new Error("native_proxy_unavailable");
      },
    };
  }

  private readRecorderState(): NativeRecorderState {
    return this.readRecorderStateFromRaw(this.raw.getState?.());
  }

  private readRecorderStateFromRaw(rawState?: string | null): NativeRecorderState {
    const parsed = parseLegacyState(rawState);
    const status = mapLegacyRecorderStatus(parsed?.recording_state);
    const queuedClips = Math.max(
      0,
      Math.floor(parsed?.recording_queued ?? parsed?.recording_queue_count ?? 0),
    );
    const queuedBytes = Math.max(0, Math.floor(parsed?.recording_queue_bytes ?? 0));
    const queuedDurationSeconds = Math.max(
      0,
      Math.floor(
        parsed?.recording_queue_duration_seconds ?? queuedBytes / 32_000,
      ),
    );
    const maxQueueDurationSeconds = Math.max(
      1,
      Math.floor(parsed?.recording_queue_max_duration_seconds ?? 12 * 3600),
    );
    const elapsedSeconds =
      status !== "idle" && typeof parsed?.recording_elapsed_ms === "number" && Number.isFinite(parsed.recording_elapsed_ms)
        ? Math.max(0, Math.floor(parsed.recording_elapsed_ms / 1000))
        : 0;
    const errText = typeof parsed?.recording_error === "string" && parsed.recording_error.trim()
      ? parsed.recording_error.trim()
      : null;
    return {
      status,
      elapsedSeconds,
      queuedClips,
      queuedBytes,
      uploading: parsed?.recording_uploading,
      queuedForCurrent: parsed?.recording_queue_current,
      queuedByTarget: parsed?.recording_queue_targets,
      retryState: parsed?.recording_retry,
      queuedDurationSeconds,
      maxQueueDurationSeconds,
      uploadedClips: Math.max(0, Math.floor(parsed?.recording_clips ?? 0)),
      evictedClips: Math.max(0, Math.floor(parsed?.recording_evicted ?? 0)),
      diskEvictions: Math.max(0, Math.floor(parsed?.recording_disk_evicted ?? 0)),
      boundTargetId: parsed?.recording_target_id || parsed?.active_target_id || parsed?.active_target || parsed?.mode || null,
      boundTargetUrl: parsed?.recording_target_url || parsed?.backend || null,
      silenced: status === "recording" && parsed?.recording_silenced === true,
      lastError: errText,
      lowPower: parsed?.low_power === true,
      batteryPct:
        typeof parsed?.battery_pct === "number" && Number.isFinite(parsed.battery_pct)
          ? Math.max(0, Math.min(100, Math.round(parsed.battery_pct)))
          : null,
    };
  }

  private readLocalHostStatus(overrideRaw?: string): LocalHostStatus {
    const parsed = parseLegacyState(overrideRaw ?? this.raw.getState?.());
    const loopbackUrl = parsed?.loopback_url ?? "http://127.0.0.1:8766";
    const rustBinaryAvailable = parsed?.rust_server_available === true;
    const localAuthReady = parsed?.local_auth_ready === true;
    const instanceId =
      typeof parsed?.instance_id === "string" && parsed.instance_id.trim()
        ? parsed.instance_id.trim()
        : null;
    const hasExplicitRunning = typeof parsed?.local_host_running === "boolean";
    const running = hasExplicitRunning
      ? Boolean(parsed?.local_host_running)
      : parsed?.mode === "local" && Boolean(parsed?.backend);
    const reportedRuntime = parsed?.local_host_runtime ?? (rustBinaryAvailable ? "rust" : "none");
    const runtime = running && reportedRuntime === "rust" ? "rust" : "none";
    const lastError =
      typeof parsed?.local_host_error === "string" && parsed.local_host_error.trim()
        ? parsed.local_host_error.trim()
        : null;
    return {
      available: rustBinaryAvailable,
      running,
      url: loopbackUrl,
      runtime,
      preferredRuntime: "rust",
      rustBinaryAvailable,
      localAuthReady,
      instanceId,
      lastError,
    };
  }
}

export interface BrowserMockBridgeOptions {
  initialPermission?: MicPermissionState;
  initialQueuedClips?: number;
  initialLocalHostRunning?: boolean;
  localHostUrl?: string;
  initialLowPower?: boolean;
  initialBatteryPct?: number | null;
  initialPreferredRuntime?: LocalRuntimeChoice;
  rustBinaryAvailable?: boolean;
  localAuthReady?: boolean;
  instanceId?: string | null;
  initialTargetsConfig?: PersistedTargetsConfig | null;
  initialTokens?: Record<string, string>;
  storage?: StorageLike | null;
}

const MOCK_TARGETS_STORAGE_KEY = "memobaton_targets_v1";
const LEGACY_MOCK_TARGETS_STORAGE_KEY = "memophin_targets_v1";
const MOCK_TOKEN_STORAGE_PREFIX = "memobaton_token:";
const LEGACY_MOCK_TOKEN_STORAGE_PREFIX = "memophin_token:";

/**
 * Pure in-memory mock bridge for standalone browser preview and automated tests.
 */
export class BrowserMockBridge implements NativeBridge {
  readonly kind = "browser_mock" as const;
  readonly bridgeVersion = "1.2.0";
  private permission: MicPermissionState;
  private status: NativeRecorderStatus = "idle";
  private accumulatedMs = 0;
  private segmentStartedAtMs: number | null = null;
  private queuedClips: number;
  private queuedBytes: number;
  private localHostRunning: boolean;
  private localHostUrl: string;
  private lowPower: boolean;
  private batteryPct: number | null;
  private preferredRuntime: LocalRuntimeChoice;
  private rustBinaryAvailable: boolean;
  private localAuthReady: boolean;
  private instanceId: string | null;
  private lastError: string | null = null;
  private persistedTargets: PersistedTargetsConfig | null;
  private readonly storage: StorageLike | null;
  private tokens = new Map<string, string>();
  readonly device: NativeBridge["device"];

  constructor(options: BrowserMockBridgeOptions = {}) {
    this.permission = options.initialPermission ?? "prompt";
    this.queuedClips = options.initialQueuedClips ?? 0;
    this.queuedBytes = this.queuedClips * 64_000;
    this.localHostRunning = options.initialLocalHostRunning ?? false;
    this.localHostUrl = options.localHostUrl ?? "http://127.0.0.1:8766";
    this.lowPower = options.initialLowPower ?? false;
    this.batteryPct = options.initialBatteryPct ?? 82;
    this.preferredRuntime = options.initialPreferredRuntime ?? "rust";
    this.rustBinaryAvailable = options.rustBinaryAvailable ?? false;
    this.localAuthReady = options.localAuthReady ?? false;
    this.instanceId = options.instanceId ?? null;
    this.storage = options.storage ?? null;
    this.persistedTargets = options.initialTargetsConfig
      ? sanitizeTargetsConfigForPersistence(options.initialTargetsConfig)
      : null;

    if (options.initialTokens) {
      for (const [k, v] of Object.entries(options.initialTokens)) {
        const trimmed = v.trim();
        if (trimmed) {
          this.tokens.set(k, trimmed);
          this.storage?.setItem(`${MOCK_TOKEN_STORAGE_PREFIX}${k}`, trimmed);
        }
      }
    }

    this.device = {
      recorder: {
        start: async () => {
          if (this.permission !== "granted") {
            this.lastError = ui("尚未授予麦克风权限", "Microphone permission missing");
            throw new Error("mic_permission_denied");
          }
          this.lastError = null;
          this.status = "recording";
          this.segmentStartedAtMs = Date.now();
          return this.snapshot();
        },
        pause: async () => {
          if (this.status === "recording") {
            this.flushElapsed();
            this.status = "paused";
          }
          return this.snapshot();
        },
        resume: async () => {
          if (this.status === "paused" || this.status === "interrupted") {
            this.status = "recording";
            this.segmentStartedAtMs = Date.now();
          }
          return this.snapshot();
        },
        stop: async () => {
          if (this.status === "recording") {
            this.flushElapsed();
          }
          if (this.accumulatedMs >= 1000) {
            this.queuedClips += 1;
            this.queuedBytes += 64_000;
          }
          this.status = "idle";
          this.accumulatedMs = 0;
          this.segmentStartedAtMs = null;
          return this.snapshot();
        },
        getState: async () => this.snapshot(),
        triggerQueueDrain: async () => this.snapshot(),
      },
      permissions: {
        checkMic: async () => this.permission,
        requestMic: async () => {
          this.permission = "granted";
          this.lastError = null;
          return this.permission;
        },
      },
      backend: {
        getLocalHostStatus: async () => this.localHostSnapshot(),
        startLocalHost: async () => {
          this.localHostRunning = true;
          return this.localHostSnapshot();
        },
        stopLocalHost: async () => {
          this.localHostRunning = false;
          return this.localHostSnapshot();
        },
        setLocalRuntime: async (runtime: LocalRuntimeChoice) => {
          this.preferredRuntime = runtime;
          return this.localHostSnapshot();
        },
        setActiveTarget: async () => {
          // No-op in pure browser mock.
        },
      },
      storage: {
        loadTargets: async () => {
          if (this.storage) {
            const raw =
              this.storage.getItem(MOCK_TARGETS_STORAGE_KEY) ??
              this.storage.getItem(LEGACY_MOCK_TARGETS_STORAGE_KEY);
            return parsePersistedTargetsConfig(raw);
          }
          return this.persistedTargets
            ? sanitizeTargetsConfigForPersistence(this.persistedTargets)
            : null;
        },
        saveTargets: async (cfg: PersistedTargetsConfig) => {
          const sanitized = sanitizeTargetsConfigForPersistence(cfg);
          this.persistedTargets = sanitized;
          this.storage?.setItem(MOCK_TARGETS_STORAGE_KEY, JSON.stringify(sanitized));
        },
      },
      credentials: {
        get: (targetId: string) => {
          if (this.storage) {
            const val =
              this.storage.getItem(`${MOCK_TOKEN_STORAGE_PREFIX}${targetId}`) ??
              this.storage.getItem(`${LEGACY_MOCK_TOKEN_STORAGE_PREFIX}${targetId}`);
            return (val ?? "").trim();
          }
          return this.tokens.get(targetId) ?? "";
        },
        set: (targetId: string, token: string) => {
          const trimmed = token.trim();
          if (!trimmed) {
            this.tokens.delete(targetId);
            this.storage?.removeItem(`${MOCK_TOKEN_STORAGE_PREFIX}${targetId}`);
            this.storage?.removeItem(`${LEGACY_MOCK_TOKEN_STORAGE_PREFIX}${targetId}`);
            return;
          }
          this.tokens.set(targetId, trimmed);
          this.storage?.setItem(`${MOCK_TOKEN_STORAGE_PREFIX}${targetId}`, trimmed);
        },
        clear: (targetId: string) => {
          this.tokens.delete(targetId);
          this.storage?.removeItem(`${MOCK_TOKEN_STORAGE_PREFIX}${targetId}`);
          this.storage?.removeItem(`${LEGACY_MOCK_TOKEN_STORAGE_PREFIX}${targetId}`);
        },
      },
    };
  }

  private localHostSnapshot(): LocalHostStatus {
    return {
      available: this.rustBinaryAvailable,
      running: this.localHostRunning,
      url: this.localHostUrl,
      runtime: this.localHostRunning ? "mock" : "none",
      preferredRuntime: this.preferredRuntime,
      rustBinaryAvailable: this.rustBinaryAvailable,
      localAuthReady: this.localAuthReady,
      instanceId: this.instanceId,
      lastError: null,
    };
  }

  private flushElapsed(): void {
    if (this.segmentStartedAtMs !== null) {
      this.accumulatedMs += Math.max(0, Date.now() - this.segmentStartedAtMs);
      this.segmentStartedAtMs = null;
    }
  }

  private snapshot(): NativeRecorderState {
    const liveMs =
      this.status === "recording" && this.segmentStartedAtMs !== null
        ? Math.max(0, Date.now() - this.segmentStartedAtMs)
        : 0;
    return {
      status: this.status,
      elapsedSeconds: Math.floor((this.accumulatedMs + liveMs) / 1000),
      queuedClips: this.queuedClips,
      queuedBytes: this.queuedBytes,
      boundTargetId: this.localHostRunning ? "local-rust" : null,
      boundTargetUrl: this.localHostRunning ? this.localHostUrl : null,
      lastError: this.lastError,
      lowPower: this.lowPower,
      batteryPct: this.batteryPct,
    };
  }
}

export function createNativeBridge(win?: AndroidBridgeWindowLike | null): NativeBridge | null {
  const candidate = win ?? (typeof window !== "undefined" ? (window as AndroidBridgeWindowLike) : null);
  const injected = candidate?.memobatonAndroid ?? candidate?.memophinAndroid;
  if (injected && typeof injected.getState === "function") {
    return new AndroidWebViewBridge(injected);
  }
  return null;
}
