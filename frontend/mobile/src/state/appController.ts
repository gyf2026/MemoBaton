import { DisplayError } from "../displayError.ts";
import { language, ui, english } from "../../../shared/src/ui.ts";
import {
  ApiError,
  FetchRequestAdapter,
  MemophinClient,
  isAbortError,
  isLlmNotConfigured,
  matchesPreview,
  pairingError,
  parsePairingLink,
  type AskHistoryItem,
  type AskSourceItem,
  type BackendTarget,
  type LlmConfigInput,
  type MemoryItem,
  type ModelConfiguredFlags,
  type PairingPreviewResult,
  type PluginInfo,
  type PluginsStatusResponseShape,
  type RequestAdapter,
} from "../sdk/index.ts";
import { MemoryCredentialStore } from "../sdk/index.ts";
import {
  NativeProxyRequestAdapter,
  mobileTargetRuntime,
  type LocalHostStatus,
  type LocalRuntimeChoice,
  type MicPermissionState,
  type NativeBridge,
  type NativeRecorderState,
} from "../bridge/nativeBridge.ts";

export type MobileTab = "home" | "memories" | "record" | "ask" | "settings";

export interface AskEntry {
  id: string;
  question: string;
  answer: string;
  sources: AskSourceItem[];
  model?: string;
  usedLlm: boolean;
  errorCode?: string;
  targetId: string;
  targetLabel: string;
  createdAt: string;
}

export interface TargetSwitchError {
  attemptedTargetId: string;
  attemptedLabel: string;
  code: string;
  status: number;
  message: string;
}

export const MEMORIES_PAGE_SIZE = 20;

export interface MobileAppSnapshot {
  targets: BackendTarget[];
  activeTargetId: string;
  activeTarget: BackendTarget;
  /** Changes whenever active target, instanceId, or credential/session epoch changes. */
  identityScopeKey: string;
  connectionError: string | null;
  lastErrorStatus: number | null;
  switchError: TargetSwitchError | null;
  switchingTargetId: string | null;
  todos: string[];
  todoState: "unavailable" | "denied" | "ready" | "loading";
  memories: MemoryItem[];
  memoriesQuery: string;
  memoriesLoading: boolean;
  memoriesHasMore: boolean;
  memoriesNextOffset: number | null;
  memoriesLoadingMore: boolean;
  memoriesError: string | null;
  memoriesErrorStatus: number | null;
  plugins: Record<string, PluginInfo>;
  pluginsLoading: boolean;
  pluginsError: string | null;
  pluginsErrorStatus: number | null;
  askEntries: AskEntry[];
  askLoading: boolean;
  askError: string | null;
  askErrorCode: string | null;
  llmConfigured: ModelConfiguredFlags | null;
  llmBusy: boolean;
  llmActionMessage: string | null;
  llmActionError: string | null;
  organizeBusy: boolean;
  organizeResultMessage: string | null;
  recordingAuthState: "unknown" | "ok" | "unauthorized" | "error";
  recordingAuthMessage: string | null;
  pairingBusy: boolean;
  pairingPreview: {
    baseUrl: string;
    secret: string;
    preview: PairingPreviewResult;
  } | null;
  pairingMessage: string | null;
  pairingError: string | null;
  micPermission: MicPermissionState;
  recorder: NativeRecorderState;
  localHost: LocalHostStatus;
  localHostStarting: boolean;
  bridgeKind: NativeBridge["kind"];
  bridgeVersion: string;
  pluginMutationCount: number;
  lastMutatedTargetId: string | null;
}

export interface MobileAppControllerOptions {
  bridge: NativeBridge;
  targets?: BackendTarget[];
  initialTargetId?: string;
  requestAdapter?: RequestAdapter;
  probeBeforeSwitch?: boolean;
  loadPageData?: boolean;
}

export const DEFAULT_TARGETS: BackendTarget[] = [
  {
    id: "local-rust",
    mode: "local",
    runtime: "rust",
    baseUrl: "http://127.0.0.1:8766",
    label: ui("本地 Memo", "Local Memo"),
    credentialRef: "local-rust",
    instanceId: null,
    status: "offline",
  },
  {
    id: "remote-rust",
    mode: "remote",
    runtime: "remote",
    baseUrl: "",
    label: ui("远程 Memo", "Remote Memo"),
    credentialRef: "remote-rust",
    instanceId: null,
    status: "idle",
  },
];

export function normalizeOrigin(rawUrl: string): string {
  const trimmed = rawUrl.trim();
  if (!trimmed) return "";
  try {
    return new URL(trimmed).origin.toLowerCase();
  } catch {
    return trimmed.toLowerCase().replace(/\/+$/, "");
  }
}

const EMPTY_RECORDER: NativeRecorderState = {
  status: "idle",
  elapsedSeconds: 0,
  queuedClips: 0,
  queuedBytes: 0,
  boundTargetId: null,
  boundTargetUrl: null,
  lastError: null,
  lowPower: false,
  batteryPct: null,
};

const EMPTY_LOCAL_HOST: LocalHostStatus = {
  available: false,
  running: false,
  url: "http://127.0.0.1:8766",
  runtime: "none",
  preferredRuntime: "rust",
  rustBinaryAvailable: false,
  localAuthReady: false,
  instanceId: null,
  lastError: null,
};

export class MobileAppController {
  private readonly bridge: NativeBridge;
  private readonly requestAdapter: RequestAdapter;
  private readonly probeBeforeSwitch: boolean;
  private readonly client: MemophinClient;
  private readonly listeners = new Set<() => void>();
  private readonly askEntriesByTarget = new Map<string, AskEntry[]>();
  private todoRequestGen = 0;
  private memoriesRequestGen = 0;
  private sessionEpoch = 0;
  private localHostPollTimer: ReturnType<typeof setTimeout> | null = null;
  private localHostPollAttempts = 0;
  private autoStartWaitTimer: ReturnType<typeof setTimeout> | null = null;
  private disposed = false;
  private state: MobileAppSnapshot;

  private readonly loadPageData: boolean;
  constructor(options: MobileAppControllerOptions) {
    this.loadPageData = options.loadPageData ?? true;
    this.bridge = options.bridge;
    this.requestAdapter =
      options.requestAdapter ??
      (this.bridge.device.request
        ? new NativeProxyRequestAdapter(this.bridge)
        : new FetchRequestAdapter());
    this.probeBeforeSwitch = options.probeBeforeSwitch ?? true;

    const targets = (options.targets ?? DEFAULT_TARGETS).map((t) => ({ ...t }));
    const initialTarget =
      targets.find((t) => t.id === options.initialTargetId) ?? targets[0];

    this.client = new MemophinClient({
      langProvider: () => language,
      target: initialTarget,
      requestAdapter: this.requestAdapter,
      credentialStore: this.bridge.device.credentials,
      onUnauthorized: (err, target) => {
        if (target.id !== this.state.activeTargetId) return;
        this.invalidateIdentityState(target.id);
        this.updateTargetStatus(target.id, "unauthorized");
        this.state = {
          ...this.state,
          connectionError: err.message || ui("访问未授权（401/403），请更新令牌", "Unauthorized (401/403). Update your token."),
          lastErrorStatus: err.status,
        };
        this.emit();
      },
    });

    this.state = {
      targets,
      activeTargetId: initialTarget.id,
      activeTarget: { ...initialTarget },
      identityScopeKey: `${initialTarget.id}::${initialTarget.instanceId ?? ""}::0`,
      connectionError: initialTarget.baseUrl ? null : ui("未配置后端地址，已进入离线模式", "No server address. Working offline."),
      lastErrorStatus: null,
      switchError: null,
      switchingTargetId: null,
      todos: [],
      todoState: "unavailable",
      memories: [],
      memoriesQuery: "",
      memoriesLoading: false,
      memoriesHasMore: false,
      memoriesNextOffset: null,
      memoriesLoadingMore: false,
      memoriesError: null,
      memoriesErrorStatus: null,
      plugins: {},
      pluginsLoading: false,
      pluginsError: null,
      pluginsErrorStatus: null,
      askEntries: [],
      askLoading: false,
      askError: null,
      askErrorCode: null,
      llmConfigured: null,
      llmBusy: false,
      llmActionMessage: null,
      llmActionError: null,
      organizeBusy: false,
      organizeResultMessage: null,
      recordingAuthState: "unknown",
      recordingAuthMessage: null,
      pairingBusy: false,
      pairingPreview: null,
      pairingMessage: null,
      pairingError: null,
      micPermission: "unknown",
      recorder: EMPTY_RECORDER,
      localHost: EMPTY_LOCAL_HOST,
      localHostStarting: false,
      bridgeKind: this.bridge.kind,
      bridgeVersion: this.bridge.bridgeVersion,
      pluginMutationCount: 0,
      lastMutatedTargetId: null,
    };
  }

  get device() { return this.bridge.device; }

  getClient(): MemophinClient {
    return this.client;
  }

  getSnapshot(): MobileAppSnapshot {
    return this.state;
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  private computeIdentityScopeKey(
    targetId = this.state.activeTargetId,
    instanceId = this.state.activeTarget.instanceId ?? null,
    epoch = this.sessionEpoch,
  ): string {
    return `${targetId}::${instanceId ?? ""}::${epoch}`;
  }

  private emit(): void {
    const scopeKey = this.computeIdentityScopeKey();
    if (this.state.identityScopeKey !== scopeKey) {
      this.state = { ...this.state, identityScopeKey: scopeKey };
    }
    for (const listener of this.listeners) {
      listener();
    }
  }

  noteConnection(target: BackendTarget, online: boolean): void {
    const current = this.state.activeTarget;
    const status = online ? "online" : "offline";
    if (this.state.switchingTargetId || current.id !== target.id || current.baseUrl !== target.baseUrl ||
        current.instanceId !== target.instanceId || current.status === status) return;
    this.updateTargetStatus(current.id, status);
    this.emit();
  }

  private updateTargetStatus(targetId: string, status: BackendTarget["status"]): void {
    const targets = this.state.targets.map((t) =>
      t.id === targetId ? { ...t, status } : t,
    );
    const activeTarget =
      targets.find((t) => t.id === this.state.activeTargetId) ?? this.state.activeTarget;
    this.state = { ...this.state, targets, activeTarget };
    if (activeTarget.status !== "online") {
      this.todoRequestGen += 1;
      this.state = { ...this.state, todos: [], todoState: "unavailable" };
    }
  }

  private async syncNativeTarget(target: BackendTarget, tokenOverride?: string): Promise<void> {
    if (!this.bridge.device.backend.setActiveTarget) return;
    const token =
      tokenOverride !== undefined
        ? tokenOverride
        : await this.bridge.device.credentials.get(target.credentialRef || target.id);
    const runtime = mobileTargetRuntime(target.mode, target.runtime);
    await this.bridge.device.backend.setActiveTarget(target.mode, target.baseUrl, token ?? "", {
      targetId: target.id,
      runtime,
      instanceId: target.instanceId ?? null,
    });
  }

  private persistTargets(): Promise<void> {
    if (!this.bridge.device.storage?.saveTargets) return Promise.resolve();
    return this.bridge.device.storage.saveTargets({
      activeTargetId: this.state.activeTargetId,
      targets: this.state.targets,
    });
  }

  async boot(): Promise<void> {
    // Restore persisted targets & activeTargetId BEFORE syncing native target.
    if (this.bridge.device.storage?.loadTargets) {
      const persisted = await this.bridge.device.storage.loadTargets();
      if (persisted && persisted.targets.length > 0) {
        const restoredTargets: BackendTarget[] = persisted.targets.map((t) => ({
          ...t,
          status: t.baseUrl.trim() ? "idle" : "offline",
        }));
        const restoredActive =
          restoredTargets.find((t) => t.id === persisted.activeTargetId) ?? restoredTargets[0];
        this.client.switchTarget(restoredActive);
        this.state = {
          ...this.state,
          targets: restoredTargets,
          activeTargetId: restoredActive.id,
          activeTarget: { ...restoredActive },
          connectionError: restoredActive.baseUrl.trim()
            ? null
            : ui("未配置后端地址，已进入离线模式", "No server address. Working offline."),
          askEntries: this.askEntriesByTarget.get(restoredActive.id) ?? [],
        };
      }
    }

    // The test app runs alongside production. Bind only to this host's loopback port.
    if (this.bridge.kind === "android_webview") {
      const { url } = await this.bridge.device.backend.getLocalHostStatus();
      if (!url || !/^http:\/\/127\.0\.0\.1:[1-9]\d{0,4}$/.test(url) || Number(url.split(":")[2]) > 65535)
        throw new DisplayError(ui("本机服务地址无效，请重新启动应用", "Invalid local address. Restart the app."));
      const targets = this.state.targets.map((t) => t.mode === "local" ? { ...t, baseUrl: url } : t);
      const activeTarget = targets.find((t) => t.id === this.state.activeTargetId)!;
      this.client.switchTarget(activeTarget);
      this.state = { ...this.state, targets, activeTarget };
    }
    await this.syncNativeTarget(this.state.activeTarget);
    const deviceState = await this.readDeviceState();
    this.state = { ...this.state, ...deviceState };
    this.emit();

    // Never auto-start local Core when active target is remote.
    if (this.state.activeTarget.baseUrl.trim()) {
      await this.refreshBackendData();
    } else {
      this.updateTargetStatus(this.state.activeTargetId, "offline");
      this.state = {
        ...this.state,
        connectionError: ui("尚未配置后端地址，可先本地录音或前往「我的」配置连接。", "No server address. Record locally or configure a connection in Settings."),
      };
      this.emit();
    }
  }

  private async readDeviceState(): Promise<{
    micPermission: MicPermissionState;
    recorder: NativeRecorderState;
    localHost: LocalHostStatus;
  }> {
    const [micRes, recRes, hostRes] = await Promise.allSettled([
      this.bridge.device.permissions.checkMic(),
      this.bridge.device.recorder.getState(),
      this.bridge.device.backend.getLocalHostStatus(),
    ]);
    return {
      micPermission: micRes.status === "fulfilled" ? micRes.value : "unknown",
      recorder: recRes.status === "fulfilled" ? recRes.value : this.state.recorder,
      localHost: hostRes.status === "fulfilled" ? hostRes.value : this.state.localHost,
    };
  }

  async refreshDeviceState(): Promise<void> {
    const deviceState = await this.readDeviceState();
    this.state = { ...this.state, ...deviceState };
    this.emit();
  }

  dispose(): void {
    this.disposed = true;
    this.clearLocalHostPoll();
    this.clearAutoStartWaitTimer();
  }

  private clearAutoStartWaitTimer(): void {
    if (this.autoStartWaitTimer !== null) {
      clearTimeout(this.autoStartWaitTimer);
      this.autoStartWaitTimer = null;
    }
  }

  private async waitForLocalHostReady(initialError: string | null): Promise<boolean> {
    if (this.state.localHost.running && this.state.localHost.localAuthReady) {
      return true;
    }
    if (
      !this.state.localHost.running &&
      this.state.localHost.lastError &&
      this.state.localHost.lastError !== initialError
    ) {
      return false;
    }
    const maxAttempts = 30;
    for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
      if (this.disposed) return false;
      await new Promise<void>((resolve) => {
        this.autoStartWaitTimer = setTimeout(() => {
          this.autoStartWaitTimer = null;
          resolve();
        }, 400);
        if (typeof (this.autoStartWaitTimer as { unref?: () => void }).unref === "function") {
          (this.autoStartWaitTimer as { unref: () => void }).unref();
        }
      });
      if (this.disposed) return false;
      await this.refreshDeviceState();
      if (this.state.localHost.running && this.state.localHost.localAuthReady) {
        return true;
      }
      if (this.state.localHost.lastError && this.state.localHost.lastError !== initialError) {
        return false;
      }
    }
    return false;
  }

  private clearLocalHostPoll(): void {
    if (this.localHostPollTimer !== null) {
      clearTimeout(this.localHostPollTimer);
      this.localHostPollTimer = null;
    }
    this.localHostPollAttempts = 0;
  }

  private scheduleLocalHostPoll(): void {
    this.clearLocalHostPoll();
    const initialError = this.state.localHost.lastError;
    const maxAttempts = 24;
    const step = () => {
      if (this.localHostPollAttempts >= maxAttempts) {
        this.clearLocalHostPoll();
        return;
      }
      this.localHostPollAttempts += 1;
      this.localHostPollTimer = setTimeout(() => {
        void (async () => {
          const prev = this.state.localHost;
          await this.refreshDeviceState();
          const next = this.state.localHost;
          if (next.running) {
            this.clearLocalHostPoll();
            if (
              this.state.activeTarget.mode === "local" &&
              this.state.activeTarget.baseUrl.trim() &&
              (!prev.running || this.state.activeTarget.status !== "online")
            ) {
              await this.refreshBackendData();
            }
            return;
          }
          if (next.lastError && next.lastError !== initialError) {
            this.clearLocalHostPoll();
            return;
          }
          step();
        })();
      }, 750);
      if (typeof (this.localHostPollTimer as { unref?: () => void }).unref === "function") {
        (this.localHostPollTimer as { unref: () => void }).unref();
      }
    };
    step();
  }

  async handleNativeStateChange(reason = ""): Promise<void> {
    const wasRunning = this.state.localHost.running;
    const wasAuthReady = this.state.localHost.localAuthReady;
    const wasInstanceId = this.state.localHost.instanceId;
    await this.refreshDeviceState();

    const { localHost, activeTarget } = this.state;
    const isHostStateReady = reason === "host_state:core-runtime-ready";
    const isHostStateStopped =
      reason === "host_state:stopped" ||
      reason === "host_state:error" ||
      reason === "host_state:missing_rust_binary";
    if (localHost.running || isHostStateStopped) {
      this.clearLocalHostPoll();
    }

    const localReadyTransition =
      (!wasRunning && localHost.running) ||
      (!wasAuthReady && localHost.localAuthReady) ||
      (wasInstanceId !== localHost.instanceId && Boolean(localHost.instanceId));

    if (activeTarget.mode === "local" && activeTarget.baseUrl.trim()) {
      if (
        isHostStateReady ||
        localReadyTransition ||
        (localHost.running && activeTarget.status !== "online")
      ) {
        await this.refreshBackendData();
      } else if (isHostStateStopped && !localHost.running && activeTarget.status === "online") {
        this.updateTargetStatus(activeTarget.id, "offline");
        this.state = {
          ...this.state,
          connectionError: localHost.lastError || ui("本地主机已停止", "Local service stopped"),
        };
        this.emit();
      }
    }
  }

  /**
   * Invalidates all cached/in-memory identity-scoped data and aborts in-flight
   * requests for the given target without ever touching native recording queues.
   */
  private invalidateIdentityState(
    targetId: string,
    options: { clearMemoriesQuery?: boolean } = {},
  ): void {
    this.client.invalidateTargetCache(targetId);
    this.askEntriesByTarget.delete(targetId);

    if (targetId !== this.state.activeTargetId) {
      return;
    }

    this.sessionEpoch += 1;
    this.memoriesRequestGen += 1;
    this.client.invalidateSession();

    this.state = {
      ...this.state,
      todos: [],
      todoState: "unavailable",
      memories: [],
      ...(options.clearMemoriesQuery ? { memoriesQuery: "" } : {}),
      memoriesLoading: false,
      memoriesHasMore: false,
      memoriesNextOffset: null,
      memoriesLoadingMore: false,
      memoriesError: null,
      memoriesErrorStatus: null,
      plugins: {},
      pluginsLoading: false,
      pluginsError: null,
      pluginsErrorStatus: null,
      askEntries: [],
      askLoading: false,
      askError: null,
      askErrorCode: null,
      llmConfigured: null,
      llmBusy: false,
      llmActionMessage: null,
      llmActionError: null,
      organizeBusy: false,
      organizeResultMessage: null,
      recordingAuthState: "unknown",
      recordingAuthMessage: null,
    };
  }

  private isStaleSession(targetId: string, epoch: number): boolean {
    return targetId !== this.state.activeTargetId || epoch !== this.sessionEpoch;
  }

  async refreshBackendData(): Promise<void> {
    const targetId = this.state.activeTargetId;
    const target = this.state.activeTarget;
    let epoch = this.sessionEpoch;
    if (!target.baseUrl.trim()) {
      this.updateTargetStatus(targetId, "offline");
      this.state = {
        ...this.state,
        connectionError: ui("未配置后端地址", "No server address"),
        lastErrorStatus: 0,
      };
      this.emit();
      return;
    }

    this.updateTargetStatus(targetId, "connecting");
    this.emit();

    try {
      // The mobile shell verifies grants separately. Recorder-only credentials cannot
      // read /api/status and should never be used to load dashboard data.
      const status: Record<string, unknown> = this.loadPageData
        ? await this.client.getStatus()
        : await this.client.getInstance();
      if (this.isStaleSession(targetId, epoch)) return;
      const observedInstanceId =
        typeof status.instance_id === "string" && status.instance_id.trim()
          ? status.instance_id.trim()
          : null;
      const currentTarget = this.state.targets.find((t) => t.id === targetId);
      let instanceChanged = false;
      let shouldPersist = false;
      let nextTargets = this.state.targets;
      let nextActiveTarget = this.state.activeTarget;

      if (!this.loadPageData && currentTarget?.instanceId && observedInstanceId !== currentTarget.instanceId) {
        throw new ApiError(409, {code:"instance_mismatch",error:ui("实例已更换，请重新配对", "Hub changed. Pair again.")});
      }
      if (observedInstanceId && currentTarget?.instanceId !== observedInstanceId) {
        if (currentTarget?.instanceId && currentTarget.instanceId !== observedInstanceId) {
          instanceChanged = true;
          this.invalidateIdentityState(targetId, { clearMemoriesQuery: true });
          epoch = this.sessionEpoch;
        }
        nextTargets = this.state.targets.map((t) =>
          t.id === targetId ? { ...t, instanceId: observedInstanceId } : t,
        );
        nextActiveTarget =
          nextTargets.find((t) => t.id === this.state.activeTargetId) ?? nextActiveTarget;
        shouldPersist = true;
      }

      const rawModelCfg = status.model_configured;
      const modelConfigured: ModelConfiguredFlags | null =
        rawModelCfg && typeof rawModelCfg === "object"
          ? {
              ask: Boolean((rawModelCfg as Partial<ModelConfiguredFlags>).ask),
              organize: Boolean((rawModelCfg as Partial<ModelConfiguredFlags>).organize),
              summary: Boolean((rawModelCfg as Partial<ModelConfiguredFlags>).summary),
            }
          : this.state.llmConfigured;

      this.state = {
        ...this.state,
        targets: nextTargets.map((t) => (t.id === targetId ? { ...t, status: "online" } : t)),
        activeTarget:
          nextActiveTarget.id === targetId
            ? { ...nextActiveTarget, status: "online" }
            : nextActiveTarget,
        connectionError: null,
        lastErrorStatus: null,
        llmConfigured: instanceChanged ? (modelConfigured ?? null) : modelConfigured,
      };

      if (!this.loadPageData && shouldPersist) this.client.switchTarget(this.state.activeTarget);
      if (shouldPersist) {
        void this.persistTargets();
        void this.syncNativeTarget(this.state.activeTarget);
      }

      // If local target became online while cached localHost still reports stopped or unpaired,
      // refresh native localHost status immediately so the displayed host state stays accurate.
      if (
        this.state.activeTarget.mode === "local" &&
        (!this.state.localHost.running ||
          !this.state.localHost.localAuthReady ||
          !this.state.localHost.instanceId)
      ) {
        void this.bridge.device.backend.getLocalHostStatus().then((localHost) => {
          if (this.isStaleSession(targetId, epoch)) return;
          this.state = { ...this.state, localHost };
          this.emit();
        });
      }

      this.emit();
      if (!this.loadPageData) return;
      await Promise.all([this.loadMemories(this.state.memoriesQuery), this.loadTodos()]);
      if (this.isStaleSession(targetId, epoch)) return;
      await this.loadPlugins();
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return;
      const apiErr = error instanceof ApiError ? error : null;
      const isAuthErr = apiErr?.status === 401 || apiErr?.status === 403;
      if (isAuthErr) {
        this.invalidateIdentityState(targetId);
      }
      const nextStatus: BackendTarget["status"] = isAuthErr ? "unauthorized" : "offline";
      this.updateTargetStatus(targetId, nextStatus);
      this.state = {
        ...this.state,
        connectionError: apiErr?.message ?? ui("无法连接到后端", "Cannot connect to server"),
        lastErrorStatus: apiErr?.status ?? 0,
      };
      this.emit();
    }
  }

  async loadTodos(): Promise<void> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    const generation = ++this.todoRequestGen;
    const stale = () => this.isStaleSession(targetId, epoch) || generation !== this.todoRequestGen;
    this.state = { ...this.state, todos: [], todoState: "loading" };
    this.emit();
    try {
      const page = await this.client.context<{ items: { title: string }[] }>("list_todos", { status: "open" });
      if (stale()) return;
      if (!Array.isArray(page.items) || page.items.some(t => typeof t?.title !== "string")) {
        throw new Error("Invalid task response");
      }
      this.state = { ...this.state, todos: page.items.map(t => t.title), todoState: "ready" };
    } catch (err) {
      if (stale()) return;
      const denied = err instanceof ApiError && [401, 403].includes(err.status);
      this.state = { ...this.state, todos: [], todoState: denied ? "denied" : "unavailable" };
    }
    this.emit();
  }

  async loadMemories(query = ""): Promise<void> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    const reqGen = ++this.memoriesRequestGen;
    this.state = {
      ...this.state,
      memoriesQuery: query,
      memoriesLoading: true,
      memoriesHasMore: false,
      memoriesNextOffset: null,
      memoriesLoadingMore: false,
      memoriesError: null,
      memoriesErrorStatus: null,
    };
    this.emit();

    try {
      const trimmed = query.trim();
      const page = trimmed
        ? await this.client.searchMemories(trimmed, { limit: MEMORIES_PAGE_SIZE, offset: 0, hybrid: true })
        : await this.client.getMemories({ limit: MEMORIES_PAGE_SIZE, offset: 0 });
      if (this.isStaleSession(targetId, epoch) || reqGen !== this.memoriesRequestGen) return;
      const items = page.items ?? page.memories ?? (page as { results?: MemoryItem[] }).results ?? [];
      const hasMore = Boolean(page.has_more);
      const nextOffset = hasMore
        ? (typeof page.next_offset === "number" ? page.next_offset : items.length)
        : null;
      this.state = {
        ...this.state,
        memories: items,
        memoriesLoading: false,
        memoriesHasMore: hasMore,
        memoriesNextOffset: nextOffset,
        memoriesLoadingMore: false,
        memoriesError: null,
        memoriesErrorStatus: null,
      };
      this.emit();
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch) || reqGen !== this.memoriesRequestGen) return;
      const apiErr = error instanceof ApiError ? error : null;
      this.state = {
        ...this.state,
        memoriesLoading: false,
        memoriesLoadingMore: false,
        memoriesError: apiErr?.message ?? ui("加载记忆失败", "Cannot load memories"),
        memoriesErrorStatus: apiErr?.status ?? 0,
      };
      this.emit();
    }
  }

  async loadMoreMemories(): Promise<void> {
    if (
      !this.state.memoriesHasMore ||
      this.state.memoriesLoadingMore ||
      this.state.memoriesLoading ||
      this.state.memoriesNextOffset === null
    ) {
      return;
    }

    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    const query = this.state.memoriesQuery;
    const offset = this.state.memoriesNextOffset;
    const reqGen = this.memoriesRequestGen;

    this.state = {
      ...this.state,
      memoriesLoadingMore: true,
      memoriesError: null,
      memoriesErrorStatus: null,
    };
    this.emit();

    try {
      const trimmed = query.trim();
      const page = trimmed
        ? await this.client.searchMemories(trimmed, { limit: MEMORIES_PAGE_SIZE, offset, hybrid: true })
        : await this.client.getMemories({ limit: MEMORIES_PAGE_SIZE, offset });
      if (
        this.isStaleSession(targetId, epoch) ||
        query !== this.state.memoriesQuery ||
        reqGen !== this.memoriesRequestGen
      ) {
        return;
      }
      const items = page.items ?? page.memories ?? (page as { results?: MemoryItem[] }).results ?? [];
      const seen = new Set(this.state.memories.map((m) => m.id));
      const merged = [...this.state.memories];
      for (const item of items) {
        if (!seen.has(item.id)) {
          seen.add(item.id);
          merged.push(item);
        }
      }
      const hasMore = Boolean(page.has_more);
      const nextOffset = hasMore
        ? (typeof page.next_offset === "number" ? page.next_offset : offset + items.length)
        : null;
      this.state = {
        ...this.state,
        memories: merged,
        memoriesHasMore: hasMore,
        memoriesNextOffset: nextOffset,
        memoriesLoadingMore: false,
        memoriesError: null,
        memoriesErrorStatus: null,
      };
      this.emit();
    } catch (error) {
      if (
        isAbortError(error) ||
        this.isStaleSession(targetId, epoch) ||
        query !== this.state.memoriesQuery ||
        reqGen !== this.memoriesRequestGen
      ) {
        return;
      }
      const apiErr = error instanceof ApiError ? error : null;
      this.state = {
        ...this.state,
        memoriesLoadingMore: false,
        memoriesError: apiErr?.message ?? ui("加载更多记忆失败", "Cannot load more memories"),
        memoriesErrorStatus: apiErr?.status ?? 0,
      };
      this.emit();
    }
  }

  async loadPlugins(): Promise<void> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    this.state = {
      ...this.state,
      pluginsLoading: true,
      pluginsError: null,
      pluginsErrorStatus: null,
    };
    this.emit();

    try {
      const res: PluginsStatusResponseShape = await this.client.getPlugins();
      if (this.isStaleSession(targetId, epoch)) return;
      this.state = {
        ...this.state,
        plugins: res.components ?? {},
        pluginsLoading: false,
        pluginsError: null,
        pluginsErrorStatus: null,
      };
      this.emit();
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return;
      const apiErr = error instanceof ApiError ? error : null;
      this.state = {
        ...this.state,
        pluginsLoading: false,
        pluginsError: apiErr?.message ?? ui("读取插件列表失败", "Cannot load plugins"),
        pluginsErrorStatus: apiErr?.status ?? 0,
      };
      this.emit();
    }
  }

  async togglePlugin(pluginId: string, enable: boolean): Promise<boolean> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    try {
      const res = enable
        ? await this.client.enablePlugin(pluginId)
        : await this.client.disablePlugin(pluginId);
      if (this.isStaleSession(targetId, epoch)) return false;
      this.state = {
        ...this.state,
        pluginMutationCount: this.state.pluginMutationCount + 1,
        lastMutatedTargetId: targetId,
        plugins: res.plugins?.components
          ? res.plugins.components
          : {
              ...this.state.plugins,
              [pluginId]: res.plugin ?? {
                ...this.state.plugins[pluginId],
                selected: enable,
                enabled: enable,
                installed: this.state.plugins[pluginId]?.installed ?? true,
                state: enable ? "running" : "off",
              },
            },
        pluginsError: null,
        pluginsErrorStatus: null,
      };
      this.emit();
      return true;
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return false;
      const apiErr = error instanceof ApiError ? error : null;
      this.state = {
        ...this.state,
        pluginsError: apiErr?.message ?? ui("插件操作失败", "Plugin operation failed"),
        pluginsErrorStatus: apiErr?.status ?? 0,
      };
      this.emit();
      return false;
    }
  }

  updateTargetUrl(targetId: string, baseUrl: string): void {
    const normalized = baseUrl.trim().replace(/\/+$/, "");
    const previous = this.state.targets.find((t) => t.id === targetId);
    if (!previous) return;

    const oldOrigin = normalizeOrigin(previous.baseUrl);
    const newOrigin = normalizeOrigin(normalized);
    const originChanged = oldOrigin !== newOrigin;

    const targets = this.state.targets.map((t) =>
      t.id === targetId
        ? {
            ...t,
            baseUrl: normalized,
            ...(originChanged ? { instanceId: null, status: "idle" as const } : {}),
          }
        : t,
    );
    const activeTarget =
      targets.find((t) => t.id === this.state.activeTargetId) ?? this.state.activeTarget;

    if (originChanged) {
      this.bridge.device.credentials.clear(targetId);
      this.invalidateIdentityState(targetId, { clearMemoriesQuery: true });
    }

    const isActive = targetId === this.state.activeTargetId;
    this.state = {
      ...this.state,
      targets,
      activeTarget,
      ...(originChanged && isActive
        ? {
            connectionError: normalized ? null : ui("未配置后端地址，已进入离线模式", "No server address. Working offline."),
            lastErrorStatus: null,
          }
        : {}),
    };

    if (isActive) {
      this.client.switchTarget(activeTarget);
      void this.syncNativeTarget(activeTarget, originChanged ? "" : undefined);
    }
    void this.persistTargets();
    this.emit();
  }

  async setTargetToken(targetId: string, token: string): Promise<void> {
    const previousToken = (this.bridge.device.credentials.get(targetId) ?? "").trim();
    const nextToken = token.trim();
    const changed = previousToken !== nextToken;
    const isActive = targetId === this.state.activeTargetId;

    if (changed) {
      this.invalidateIdentityState(targetId);
    }

    await this.bridge.device.credentials.set(targetId, token);

    if (isActive) {
      if (changed) {
        this.state = {
          ...this.state,
          connectionError: null,
          lastErrorStatus: null,
        };
      }
      await this.syncNativeTarget(this.state.activeTarget);
    }
    this.emit();

    if (changed && isActive && this.state.activeTarget.baseUrl.trim()) {
      await this.refreshBackendData();
    }
  }

  // Check a saved center without moving the native target or sending its token.
  async checkRemoteCenter(target: BackendTarget): Promise<void> {
    const { instance_id } = await this.createAnonPairingClient(target.baseUrl).getInstance();
    if (!instance_id || (target.instanceId && target.instanceId !== instance_id))
      throw new DisplayError(ui("中心实例已变化，请重新配对", "Hub changed. Pair again."));
  }

  async switchTarget(
    nextTargetId: string,
    options: { force?: boolean } = {},
  ): Promise<{ switched: boolean; error?: TargetSwitchError }> {
    if (this.state.pairingBusy || this.state.switchingTargetId) return { switched: false };
    const nextTarget = this.state.targets.find((t) => t.id === nextTargetId);
    if (!nextTarget) {
      return { switched: false };
    }

    if (nextTargetId === this.state.activeTargetId && !options.force) {
      return { switched: true };
    }

    this.state = { ...this.state, switchingTargetId: nextTargetId, switchError: null };
    this.emit();

    let probedInstanceId: string | null = null;
    if (this.probeBeforeSwitch && !options.force) {
      if (!nextTarget.baseUrl.trim()) {
        const err: TargetSwitchError = {
          attemptedTargetId: nextTarget.id,
          attemptedLabel: nextTarget.label,
          code: "no_backend_configured",
          status: 0,
          message: ui("目标尚未配置地址。已保留当前后端，可配置地址或强制切换至离线目标。", "No address set. Your connection is unchanged. Set an address or switch offline."),
        };
        this.state = { ...this.state, switchingTargetId: null, switchError: err };
        this.emit();
        return { switched: false, error: err };
      }

      const probeClient = new MemophinClient({
        langProvider: () => language,
        target: nextTarget,
        requestAdapter: this.requestAdapter,
        credentialStore: this.bridge.device.credentials,
      });

      try {
        // Probe BEFORE persisting or mutating the active native target so failed probes leave no race window.
        const statusRes = await probeClient.getStatus();
        const observed =
          typeof statusRes.instance_id === "string" && statusRes.instance_id.trim()
            ? statusRes.instance_id.trim()
            : null;
        if (observed) {
          probedInstanceId = observed;
        }
        const instRes = await probeClient.getInstance().catch(() => null);
        if (instRes && typeof instRes.instance_id === "string" && instRes.instance_id.trim()) {
          if (probedInstanceId && probedInstanceId !== instRes.instance_id.trim()) {
            throw new ApiError(409, { code: "instance_mismatch", error: ui("后端实例标识不一致", "Server identity mismatch") });
          }
          probedInstanceId = instRes.instance_id.trim();
        }
      } catch (error) {
        const apiErr = error instanceof ApiError ? error : null;
        const err: TargetSwitchError = {
          attemptedTargetId: nextTarget.id,
          attemptedLabel: nextTarget.label,
          code: apiErr?.code ?? "network_error",
          status: apiErr?.status ?? 0,
          message:
            apiErr?.status === 401 || apiErr?.status === 403
              ? ui("目标返回未授权（401/403），已保留当前后端，请更新令牌或强制切换。", "Unauthorized (401/403). Connection unchanged. Update your token or force a switch.")
              : apiErr?.message ?? ui("无法连接到目标后端，已保留当前选择。", "Cannot connect. Current selection kept."),
        };
        this.updateTargetStatus(
          nextTarget.id,
          apiErr?.status === 401 || apiErr?.status === 403 ? "unauthorized" : "offline",
        );
        this.state = { ...this.state, switchingTargetId: null, switchError: err };
        this.emit();
        return { switched: false, error: err };
      }
    }

    const committedTarget: BackendTarget = probedInstanceId
      ? { ...nextTarget, instanceId: probedInstanceId }
      : { ...nextTarget };
    const nextTargets = this.state.targets.map((t) =>
      t.id === nextTarget.id ? committedTarget : t,
    );

    // Cancel all in-flight requests against the previous target and commit atomically.
    this.sessionEpoch += 1;
    this.memoriesRequestGen += 1;
    this.client.switchTarget(committedTarget);
    const principalKey = this.client.getCurrentPrincipalKey();
    const cachedMemories = this.client
      .getCache()
      .get(committedTarget.id, principalKey, `memories:?limit=${MEMORIES_PAGE_SIZE}&offset=0`) as
      | { items?: MemoryItem[]; has_more?: boolean; next_offset?: number | null }
      | undefined;
    const cachedPlugins = this.client
      .getCache()
      .get(committedTarget.id, principalKey, "plugins") as
      | PluginsStatusResponseShape
      | undefined;

    this.state = {
      ...this.state,
      targets: nextTargets,
      activeTargetId: committedTarget.id,
      activeTarget: committedTarget,
      switchingTargetId: null,
      switchError: null,
      connectionError: null,
      lastErrorStatus: null,
      todos: [],
      todoState: "unavailable",
      memories: cachedMemories?.items ?? [],
      memoriesQuery: "",
      memoriesHasMore: false,
      memoriesNextOffset: null,
      memoriesLoadingMore: false,
      memoriesError: null,
      memoriesErrorStatus: null,
      plugins: cachedPlugins?.components ?? {},
      pluginsError: null,
      pluginsErrorStatus: null,
      askEntries: this.askEntriesByTarget.get(committedTarget.id) ?? [],
      askLoading: false,
      askError: null,
      askErrorCode: null,
      llmConfigured: null,
      llmActionMessage: null,
      llmActionError: null,
      organizeResultMessage: null,
      recordingAuthState: "unknown",
      recordingAuthMessage: null,
    };
    await this.persistTargets();
    await this.syncNativeTarget(committedTarget);
    this.emit();

    if (committedTarget.baseUrl.trim()) {
      await this.refreshBackendData();
    } else {
      this.updateTargetStatus(committedTarget.id, "offline");
      this.emit();
    }

    return { switched: true };
  }

  async removeTarget(
    targetId: string,
  ): Promise<{ removed: boolean; switchedTo?: string; error?: string }> {
    const target = this.state.targets.find((t) => t.id === targetId);
    if (!target) {
      return { removed: false, error: ui("未找到该记忆中心连接。", "Hub connection not found.") };
    }
    if (target.mode === "local") {
      return { removed: false, error: ui("本地记忆中心不能删除。", "The local hub cannot be removed.") };
    }
    if (
      this.state.recorder.status !== "idle" &&
      (targetId === this.state.activeTargetId || targetId === this.state.recorder.boundTargetId)
    ) {
      return {
        removed: false,
        error: ui("当前中心正在录音，请先停止录音再删除连接。", "Stop recording before removing the active or recording hub."),
      };
    }
    if (this.state.pairingBusy || this.state.switchingTargetId) {
      return { removed: false, error: ui("正在处理其他操作，请稍后再试。", "Busy with another operation. Try again.") };
    }
    await this.bridge.device.credentials.clear(target.credentialRef || target.id);
    const remaining = this.state.targets.filter((t) => t.id !== targetId);
    if (remaining.length === 0) {
      return { removed: false, error: ui("至少需保留一个记忆中心。", "At least one hub must remain.") };
    }
    if (this.state.activeTargetId !== targetId) {
      this.state = { ...this.state, targets: remaining };
      await this.persistTargets();
      this.emit();
      return { removed: true };
    }
    const fallback = remaining.find((t) => t.mode === "local") ?? remaining[0];
    this.sessionEpoch += 1;
    this.memoriesRequestGen += 1;
    this.client.switchTarget(fallback);
    this.state = {
      ...this.state,
      targets: remaining,
      activeTargetId: fallback.id,
      activeTarget: { ...fallback },
      switchingTargetId: null,
      switchError: null,
      connectionError: null,
      lastErrorStatus: null,
      todos: [],
      todoState: "unavailable",
      memories: [],
      memoriesQuery: "",
      memoriesHasMore: false,
      memoriesNextOffset: null,
      memoriesLoadingMore: false,
      memoriesError: null,
      memoriesErrorStatus: null,
      plugins: {},
      pluginsError: null,
      pluginsErrorStatus: null,
      askEntries: this.askEntriesByTarget.get(fallback.id) ?? [],
      askLoading: false,
      askError: null,
      askErrorCode: null,
      llmConfigured: null,
      llmActionMessage: null,
      llmActionError: null,
      organizeResultMessage: null,
      recordingAuthState: "unknown",
      recordingAuthMessage: null,
    };
    await this.persistTargets();
    await this.syncNativeTarget(fallback);
    this.emit();
    return { removed: true, switchedTo: fallback.id };
  }

  dismissSwitchError(): void {
    this.state = { ...this.state, switchError: null };
    this.emit();
  }

  private appendAskEntry(targetId: string, entry: AskEntry): void {
    const prev = this.askEntriesByTarget.get(targetId) ?? [];
    const next = [entry, ...prev];
    this.askEntriesByTarget.set(targetId, next);
    if (targetId === this.state.activeTargetId) {
      this.state = { ...this.state, askEntries: next };
    }
  }

  clearAskEntries(): void {
    this.askEntriesByTarget.delete(this.state.activeTargetId);
    this.state = { ...this.state, askEntries: [], askError: null, askErrorCode: null };
    this.emit();
  }

  async askQuestion(question: string): Promise<AskEntry | null> {
    const trimmed = question.trim();
    if (!trimmed) return null;
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    const targetLabel = this.state.activeTarget.label;
    const status = this.state.activeTarget.status;
    const nowIso = new Date().toISOString();

    if (status === "unauthorized") {
      const entry: AskEntry = {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        question: trimmed,
        answer: (english ? `Cannot ask ${targetLabel}. Update your token (401).` : `无法向「${targetLabel}」发起问答：访问未授权（401），请先更新令牌。`),
        sources: [],
        usedLlm: false,
        errorCode: "unauthorized",
        targetId,
        targetLabel,
        createdAt: nowIso,
      };
      this.appendAskEntry(targetId, entry);
      this.state = { ...this.state, askError: entry.answer, askErrorCode: "unauthorized" };
      this.emit();
      return entry;
    }

    if (status !== "online") {
      const entry: AskEntry = {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        question: trimmed,
        answer: (english ? `${targetLabel} is offline. Connect or start the local service and try again.` : `当前目标「${targetLabel}」处于离线状态，无法发起问答。联网或启动本地主机后重试。`),
        sources: [],
        usedLlm: false,
        errorCode: "offline",
        targetId,
        targetLabel,
        createdAt: nowIso,
      };
      this.appendAskEntry(targetId, entry);
      this.state = { ...this.state, askError: entry.answer, askErrorCode: "offline" };
      this.emit();
      return entry;
    }

    const existing = this.askEntriesByTarget.get(targetId) ?? [];
    const history: AskHistoryItem[] = existing
      .filter((e) => e.usedLlm)
      .slice(0, 6)
      .reverse()
      .flatMap((e) => [
        { role: "user", content: e.question },
        { role: "assistant", content: e.answer },
      ]);

    this.state = { ...this.state, askLoading: true, askError: null, askErrorCode: null };
    this.emit();

    try {
      const res = await this.client.ask(trimmed, history);
      if (this.isStaleSession(targetId, epoch)) return null;
      const entry: AskEntry = {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        question: trimmed,
        answer: res.answer,
        sources: Array.isArray(res.sources) ? res.sources : [],
        model: res.model,
        usedLlm: res.used_llm !== false,
        targetId,
        targetLabel,
        createdAt: nowIso,
      };
      this.appendAskEntry(targetId, entry);
      this.state = { ...this.state, askLoading: false, askError: null, askErrorCode: null };
      this.emit();
      return entry;
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return null;
      const apiErr = error instanceof ApiError ? error : null;
      let code = apiErr?.code || "request_failed";
      let message = apiErr?.message || ui("问答请求失败，请检查后端连接。", "Question failed. Check your connection.");
      if (isLlmNotConfigured(apiErr)) {
        code = "llm_not_configured";
        message = ui("未配置语言模型：请先在「我的」→「语言模型与整理」中配置远程或本地 LLM。", "Set up a local or remote language model in Settings first.");
      } else if (apiErr && (apiErr.status === 404 || apiErr.status === 405 || apiErr.status === 501)) {
        code = "endpoint_unavailable";
        message = ui("当前后端版本暂不支持 /api/admin/ask 问答接口。", "This server version does not support /api/admin/ask.");
      } else if (apiErr && (apiErr.status === 401 || apiErr.status === 403)) {
        code = "unauthorized";
        message = ui("访问未授权（401/403），请先更新管理员令牌。", "Unauthorized (401/403). Update your admin token.");
      }
      const entry: AskEntry = {
        id: `${Date.now()}-${Math.random().toString(36).slice(2, 6)}`,
        question: trimmed,
        answer: message,
        sources: [],
        usedLlm: false,
        errorCode: code,
        targetId,
        targetLabel,
        createdAt: nowIso,
      };
      this.appendAskEntry(targetId, entry);
      this.state = { ...this.state, askLoading: false, askError: message, askErrorCode: code };
      this.emit();
      return entry;
    }
  }

  async configureLlm(
    input: LlmConfigInput,
  ): Promise<{ ok: boolean; error?: string; code?: string }> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    this.state = { ...this.state, llmBusy: true, llmActionMessage: null, llmActionError: null };
    this.emit();
    try {
      const res = await this.client.configureLlm(input);
      if (this.isStaleSession(targetId, epoch)) return { ok: false };
      this.state = {
        ...this.state,
        llmBusy: false,
        llmConfigured: {
          ask: Boolean(res.configured),
          organize: Boolean(res.configured),
          summary: Boolean(res.configured),
        },
        llmActionMessage: res.configured
          ? (english ? `Model saved: ${res.provider} / ${res.model || ui("默认", "Default")}` : `已保存模型配置：${res.provider} / ${res.model || ui("默认", "Default")}`)
          : ui("已停用语言模型", "Language model disabled"),
        llmActionError: null,
      };
      this.emit();
      return { ok: true };
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return { ok: false };
      const apiErr = error instanceof ApiError ? error : null;
      const msg =
        apiErr?.code === "consent_required"
          ? ui("使用非本机语言模型地址需要勾选外发数据同意。", "Allow data sharing before using an external model.")
          : apiErr?.message ?? ui("保存语言模型配置失败", "Cannot save model settings");
      this.state = { ...this.state, llmBusy: false, llmActionError: msg, llmActionMessage: null };
      this.emit();
      return { ok: false, error: msg, code: apiErr?.code };
    }
  }

  async disableLlm(): Promise<{ ok: boolean; error?: string }> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    this.state = { ...this.state, llmBusy: true, llmActionMessage: null, llmActionError: null };
    this.emit();
    try {
      await this.client.disableLlm();
      if (this.isStaleSession(targetId, epoch)) return { ok: false };
      this.state = {
        ...this.state,
        llmBusy: false,
        llmConfigured: { ask: false, organize: false, summary: false },
        llmActionMessage: ui("已停用语言模型", "Language model disabled"),
        llmActionError: null,
      };
      this.emit();
      return { ok: true };
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return { ok: false };
      const msg = error instanceof ApiError ? error.message : ui("停用语言模型失败", "Cannot disable model");
      this.state = { ...this.state, llmBusy: false, llmActionError: msg, llmActionMessage: null };
      this.emit();
      return { ok: false, error: msg };
    }
  }

  async testLlm(
    input?: Partial<LlmConfigInput>,
  ): Promise<{ ok: boolean; reply?: string; model?: string; error?: string }> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    this.state = { ...this.state, llmBusy: true, llmActionMessage: null, llmActionError: null };
    this.emit();
    try {
      const res = await this.client.testLlm(input);
      if (this.isStaleSession(targetId, epoch)) return { ok: false };
      this.state = {
        ...this.state,
        llmBusy: false,
        llmActionMessage: (english ? `Connected (${res.model || "LLM"}): ${res.reply || "OK"}` : `连接成功（${res.model || "LLM"}）：${res.reply || "OK"}`),
        llmActionError: null,
      };
      this.emit();
      return { ok: true, reply: res.reply, model: res.model };
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return { ok: false };
      const msg = error instanceof ApiError ? error.message : ui("测试语言模型失败", "Model test failed");
      this.state = { ...this.state, llmBusy: false, llmActionError: msg, llmActionMessage: null };
      this.emit();
      return { ok: false, error: msg };
    }
  }

  async triggerOrganize(): Promise<{
    ok: boolean;
    createdMemories?: number;
    pending?: number;
    error?: string;
  }> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    this.state = { ...this.state, organizeBusy: true, organizeResultMessage: null };
    this.emit();
    try {
      const res = await this.client.triggerOrganize();
      if (this.isStaleSession(targetId, epoch)) return { ok: false };
      const created = Number(res.created_memories ?? 0);
      const pending = Number(res.pending ?? 0);
      this.state = {
        ...this.state,
        organizeBusy: false,
        organizeResultMessage: (english ? `Organized. New memories: ${created} · Pending: ${pending}` : `整理完成：新增记忆 ${created} 条，待处理 ${pending} 条`),
      };
      this.emit();
      if (created > 0) {
        await this.loadMemories(this.state.memoriesQuery);
      }
      return { ok: true, createdMemories: created, pending };
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return { ok: false };
      const msg = error instanceof ApiError ? error.message : ui("触发整理失败", "Cannot start organizing");
      this.state = { ...this.state, organizeBusy: false, organizeResultMessage: msg };
      this.emit();
      return { ok: false, error: msg };
    }
  }

  async verifyRecordingAuth(): Promise<{ ok: boolean; message: string }> {
    const targetId = this.state.activeTargetId;
    const epoch = this.sessionEpoch;
    try {
      const status = await this.client.getRecordingStatus();
      if (this.isStaleSession(targetId, epoch)) return { ok: false, message: ui("目标已切换", "Destination changed") };
      if (status.ready) {
        const message = ui("录音授权与后端接口均已就绪", "Recording authorized and server ready");
        this.state = { ...this.state, recordingAuthState: "ok", recordingAuthMessage: message };
        this.emit();
        return { ok: true, message };
      }
      const message = status.error || status.paused_reason || ui("后端当前暂不接收录音", "Hub is not accepting recordings");
      this.state = { ...this.state, recordingAuthState: "error", recordingAuthMessage: message };
      this.emit();
      return { ok: false, message };
    } catch (error) {
      if (isAbortError(error) || this.isStaleSession(targetId, epoch)) return { ok: false, message: ui("目标已切换", "Destination changed") };
      const apiErr = error instanceof ApiError ? error : null;
      if (apiErr && (apiErr.status === 401 || apiErr.status === 403)) {
        const message = ui("录音授权失败（401/403）：请检查令牌或重新配对。", "Recording unauthorized (401/403). Check your token or pair again.");
        this.state = {
          ...this.state,
          recordingAuthState: "unauthorized",
          recordingAuthMessage: message,
        };
        this.emit();
        return { ok: false, message };
      }
      const message = apiErr?.message || ui("无法检测录音授权，请检查后端连接。", "Cannot check recording access. Check your connection.");
      this.state = { ...this.state, recordingAuthState: "error", recordingAuthMessage: message };
      this.emit();
      return { ok: false, message };
    }
  }

  // Local device controls via NativeBridge ONLY.
  async requestMicPermission(): Promise<MicPermissionState> {
    const micPermission = await this.bridge.device.permissions.requestMic();
    this.state = { ...this.state, micPermission };
    this.emit();
    return micPermission;
  }

  async startRecording(): Promise<void> {
    const needsLocalHostStart =
      this.state.bridgeKind === "android_webview" &&
      this.state.activeTarget.mode === "local" &&
      (!this.state.localHost.running || !this.state.localHost.localAuthReady);

    if (needsLocalHostStart) {
      if (this.state.localHostStarting) return;
      const initialError = this.state.localHost.lastError;
      this.state = {
        ...this.state,
        localHostStarting: true,
        connectionError: null,
      };
      this.emit();

      try {
        await this.startLocalHost();
        const ready = await this.waitForLocalHostReady(initialError);
        this.state = { ...this.state, localHostStarting: false };
        if (!ready) {
          this.state = {
            ...this.state,
            connectionError:
              this.state.localHost.lastError || ui("本地服务启动或配对超时，请稍后重试。", "Local startup or pairing timed out. Try again later."),
          };
          this.emit();
          return;
        }
        this.emit();
        void this.refreshBackendData();
      } catch (error) {
        this.state = {
          ...this.state,
          localHostStarting: false,
          connectionError:
            this.state.localHost.lastError ||
            (error instanceof Error && error.message
              ? error.message
              : ui("本地服务启动失败，请稍后重试。", "Local startup failed. Try again later.")),
        };
        this.emit();
        return;
      }
    }

    try {
      const recorder = await this.bridge.device.recorder.start();
      this.state = { ...this.state, recorder };
      this.emit();
      if (this.state.activeTarget.baseUrl.trim()) {
        const id = this.state.activeTargetId;
        const epoch = this.sessionEpoch;
        const report = (recordingAuthMessage: string) => {
          if (this.isStaleSession(id, epoch)) return;
          this.state = { ...this.state, recordingAuthMessage };
          this.emit();
        };
        void this.client.prepareRecording().then((result) => {
          if (!result.recording_ready) report(ui("录音接收未就绪，请检查原中心和授权。", "Recording unavailable. Check the original hub and permissions."));
          else if (!result.transcription_enabled) report(ui("中心语音识别已关闭。", "Speech recognition is off on the hub."));
          else if (!result.asr_ready) {
            report(result.preparing ? ui("中心正在准备识别模型。", "The hub is preparing the speech model.") : ui("中心转写未就绪，请在中心检查运行库和模型。", "Transcription unavailable. Check the runtime and model on the hub."));
          } else if (!result.voiceprint_ready) report(ui("中心转写可用，说话人区分尚未就绪。", "Transcription ready. Speaker detection pending."));
          else report(ui("中心可接收录音，处理结果请在中心查看。", "The hub accepts recordings. Check results there."));
        }).catch(() => report(ui("无法核对中心识别状态，请检查连接和授权。", "Cannot verify recognition. Check connection and access.")));
      }
    } catch {
      const recorder = await this.bridge.device.recorder.getState();
      this.state = { ...this.state, recorder };
      this.emit();
    }
  }

  async pauseRecording(): Promise<void> {
    const recorder = await this.bridge.device.recorder.pause();
    this.state = { ...this.state, recorder };
    this.emit();
  }

  async resumeRecording(): Promise<void> {
    const recorder = await this.bridge.device.recorder.resume();
    this.state = { ...this.state, recorder };
    this.emit();
  }

  async stopRecording(): Promise<void> {
    const recorder = await this.bridge.device.recorder.stop();
    this.state = { ...this.state, recorder };
    this.emit();
  }

  async triggerSync(): Promise<void> {
    if (this.bridge.device.recorder.triggerQueueDrain) {
      const recorder = await this.bridge.device.recorder.triggerQueueDrain();
      this.state = { ...this.state, recorder };
      this.emit();
    }
    await this.refreshDeviceState();
    if (this.loadPageData && this.state.activeTarget.baseUrl.trim()) {
      await this.refreshBackendData();
    }
  }

  async startLocalHost(): Promise<void> {
    const localHost = await this.bridge.device.backend.startLocalHost();
    this.state = { ...this.state, localHost };
    this.emit();
    if (localHost.running) {
      this.clearLocalHostPoll();
      if (this.state.activeTarget.mode === "local" && this.state.activeTarget.baseUrl.trim()) {
        await this.refreshBackendData();
      }
      return;
    }
    this.scheduleLocalHostPoll();
  }

  async stopLocalHost(): Promise<void> {
    this.clearLocalHostPoll();
    const localHost = await this.bridge.device.backend.stopLocalHost();
    this.state = { ...this.state, localHost };
    if (this.state.activeTarget.mode === "local" && !localHost.running) {
      this.updateTargetStatus(this.state.activeTarget.id, "offline");
      this.state = {
        ...this.state,
        connectionError: ui("本地主机已停止", "Local service stopped"),
      };
    }
    this.emit();
  }

  clearPairingState(): void {
    this.state = {
      ...this.state,
      pairingBusy: false,
      pairingPreview: null,
      pairingMessage: null,
      pairingError: null,
    };
    this.emit();
  }

  private createAnonPairingClient(baseUrl: string): MemophinClient {
    return new MemophinClient({
      langProvider: () => language,
      target: {
        id: `pair-anon:${baseUrl}`,
        credentialRef: `pair-anon:${baseUrl}`,
        mode: "remote",
        runtime: "rust",
        baseUrl,
        label: ui("配对预览", "Pairing preview"),
        status: "connecting",
      },
      requestAdapter: this.requestAdapter,
      credentialStore: new MemoryCredentialStore(),
    });
  }

  async previewPairingUrl(rawUrl: string): Promise<{ ok: boolean; error?: string }> {
    if (this.state.pairingBusy) return { ok: false, error: ui("请等待当前配对完成。", "Wait for pairing to finish.") };
    const parsed = parsePairingLink(rawUrl);
    if (!parsed) {
      const error = ui("配对链接格式无效，请粘贴完整的 http(s)://...#pair=... 链接。", "Invalid link. Paste the full http(s)://…#pair=… link.");
      this.state = {
        ...this.state,
        pairingBusy: false,
        pairingPreview: null,
        pairingMessage: null,
        pairingError: error,
      };
      this.emit();
      return { ok: false, error };
    }

    this.state = {
      ...this.state,
      pairingBusy: true,
      pairingPreview: null,
      pairingMessage: null,
      pairingError: null,
    };
    this.emit();

    try {
      const anon = this.createAnonPairingClient(parsed.baseUrl);
      const preview = await anon.previewPairingLink(parsed.secret);
      if (!preview.valid) {
        const error = pairingError(preview.reason || preview.code) || ui("配对链接无效、已过期或已被使用。", "Invalid, expired or used link.");
        this.state = {
          ...this.state,
          pairingBusy: false,
          pairingPreview: null,
          pairingError: error,
        };
        this.emit();
        return { ok: false, error };
      }
      this.state = {
        ...this.state,
        pairingBusy: false,
        pairingPreview: { baseUrl: parsed.baseUrl, secret: parsed.secret, preview },
        pairingMessage: ui("链接有效（预览未消耗凭证），确认后即可完成配对。", "Valid link. Preview does not use it. Confirm to pair."),
        pairingError: null,
      };
      this.emit();
      return { ok: true };
    } catch (error) {
      const apiErr = error instanceof ApiError ? error : null;
      const msg = pairingError(apiErr?.code) || ui("无法预览配对链接，请检查网络或地址。", "Cannot preview link. Check your network and address.");
      this.state = {
        ...this.state,
        pairingBusy: false,
        pairingPreview: null,
        pairingError: msg,
      };
      this.emit();
      return { ok: false, error: msg };
    }
  }

  async claimPairing(options?: {
    deviceName?: string;
    expectedPurpose?: string;
  }): Promise<{ ok: boolean; targetId?: string; error?: string }> {
    if (this.state.pairingBusy || this.state.switchingTargetId || this.state.recorder.status !== "idle")
      return { ok: false, error: ui("请先结束录音并等待当前连接操作完成。", "Stop recording and wait for the connection to finish.") };
    const pending = this.state.pairingPreview;
    const epoch = this.sessionEpoch;
    const ensureCurrent = () => {
      if (this.disposed || this.state.pairingPreview !== pending || epoch !== this.sessionEpoch ||
          this.state.switchingTargetId || this.state.recorder.status !== "idle")
        throw new DisplayError(ui("配对期间连接已变化，请重新检查中心。", "Connection changed during pairing. Check the hub again."));
    };
    if (!pending) {
      const error = ui("请先预览有效的配对链接。", "Preview a valid link first.");
      this.state = { ...this.state, pairingError: error };
      this.emit();
      return { ok: false, error };
    }

    this.state = {
      ...this.state,
      pairingBusy: true,
      pairingMessage: null,
      pairingError: null,
    };
    this.emit();

    try {
      const anon = this.createAnonPairingClient(pending.baseUrl);
      const claimed = await anon.claimPairingLink({
        secret: pending.secret,
        expected_purpose: options?.expectedPurpose ?? pending.preview.purpose,
        expected_instance_id: pending.preview.instance_id,
        device_name: options?.deviceName?.trim() || undefined,
      });

      ensureCurrent();
      if (!matchesPreview(pending.preview, claimed)) {
        const error = ui("配对信息与预览不符，请重新配对。", "Pairing details differ from the preview. Pair again.");
        this.state = { ...this.state, pairingBusy: false, pairingError: error, pairingPreview: null };
        this.emit();
        return { ok: false, error };
      }

      // Each pairing is a distinct grant, even on the same instance. A queued
      // recording can only be resumed by selecting its original saved grant.
      const remoteTarget = this.state.targets.find((t) =>
        t.mode === "remote" && !t.baseUrl && !t.instanceId && t.id === "remote-rust" &&
        !this.state.recorder.queuedByTarget?.[t.id] && !this.bridge.device.credentials.get(t.id));
      const targetId = remoteTarget?.id ?? "remote-" + crypto.randomUUID();
      const credentialRef = targetId;
      const updatedTarget: BackendTarget = {
        id: targetId,
        mode: "remote",
        runtime: "rust",
        baseUrl: pending.baseUrl,
        label: claimed.display_name || claimed.token_name || claimed.name || pending.preview.display_name || ui("已配对远程", "Paired remote hub"),
        credentialRef,
        instanceId: claimed.instance_id,
        status: "idle",
      };

      const previousTargets = this.state.targets;
      const targets = remoteTarget
        ? previousTargets.map((t) => (t.id === targetId ? updatedTarget : t))
        : [...previousTargets, updatedTarget];

      // Persist the target descriptor (with new baseUrl & instanceId) BEFORE storing the credential
      // so native SecureTokenStore.putRemote validates against the newly paired target and never drops the token.
      this.state = { ...this.state, targets };
      try {
        await this.persistTargets();
        ensureCurrent();
        await this.bridge.device.credentials.set(credentialRef, claimed.token);
        ensureCurrent();
      } catch (credError) {
        this.state = { ...this.state, targets: previousTargets };
        await this.persistTargets().catch(() => undefined);
        throw credError;
      }

      this.state = {
        ...this.state,
        targets,
        pairingBusy: false,
        pairingPreview: null,
        pairingMessage: (english ? `Paired with ${updatedTarget.label} and saved a separate token.` : `已完成与「${updatedTarget.label}」的配对并保存独立令牌。`),
        pairingError: null,
      };
      this.emit();

      // Switch cleanly to the newly paired remote target and refresh data.
      const result = await this.switchTarget(targetId, { force: true });
      if (!result.switched || this.state.activeTargetId !== targetId)
        return { ok: false, error: ui("配对已保存，请在记忆中心选择该配对。", "Pairing saved. Select it in Memory hubs.") };
      return { ok: true, targetId };
    } catch (error) {
      const apiErr = error instanceof ApiError ? error : null;
      const msg = pairingError(apiErr?.code) || ui("兑换配对链接失败，请确认链接未过期或未被使用。", "Cannot redeem link. Check whether it expired or was used.");
      this.state = {
        ...this.state,
        pairingBusy: false,
        pairingError: msg,
      };
      this.emit();
      return { ok: false, error: msg };
    }
  }

  async setLocalRuntime(runtime: LocalRuntimeChoice): Promise<void> {
    if (!this.bridge.device.backend.setLocalRuntime) return;
    const localHost = await this.bridge.device.backend.setLocalRuntime(runtime);
    this.state = { ...this.state, localHost };
    this.emit();
  }
}
