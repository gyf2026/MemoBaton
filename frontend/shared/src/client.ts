import { accessKey } from "./sessions.ts";
import { audioLimit, boundedAudio, rangeTotal, readWindow, type AudioWindow } from "./recordingWindow.ts";
import {
  backendAddressKind,
  RequestGuard,
  TargetScopedCache,
  type CredentialStore,
  type RequestAdapter,
  type RequestAdapterResponse,
} from "./adapters.ts";
import {
  ApiError,
  type AddProjectBindingInput,
  type AgentPolicy,
  type AskHistoryItem,
  type AskResponse,
  type AuditLogResponse,
  type BackendTarget,
  type BackupListResponse,
  type BackupManifest,
  type BackupVerification,
  type CenterGroupStatus,
  type GroupAgentRecord,
  type GroupAgentsResponse,
  type TokenSyncPolicy,
  type CenterInviteCreateResult,
  type CenterInvitePreview,
  type CenterMemberRecord,
  type ConnectionOptions,
  type ParsedCenterInvite,
  type ContextOperation,
  type CoreStatusResponse,
  type CreateProjectInput,
  type CreateTodoInput,
  type DeleteMemoryResult,
  type DeleteOAuthClientResult,
  type DeleteRecordingResult,
  type DeviceListResponse,
  type DeviceRecord,
  type DismissWatchlistResult,
  type EditSegmentInput,
  type EditSegmentResult,
  type EnrollVoiceprintInput,
  type EnrollVoiceprintResult,
  type ForgetVoiceprintResult,
  type FunnelConfigInput,
  type FunnelConfigResult,
  type GuidedSettings,
  type HealthAlert,
  type HealthResponse,
  type IndexBatchReport,
  type ListeningStatus,
  type LlmConfigInput,
  type LlmConfigResult,
  type LlmStatusResponse,
  type LlmTestResult,
  type LowPowerStatus,
  type MemoryDetailResponse,
  type MemoryListResponse,
  type MemoryQueryParams,
  type MemorySearchResponse,
  type MergeProjectsInput,
  type NetworkStatusResponse,
  type OrganizeQueueStatus,
  type OrganizeTriggerResult,
  type PairingClaimInput,
  type PairingClaimResult,
  type PairingLinkCancelResult,
  type PairingLinkCreateInput,
  type PairingLinkCreateResult,
  type PairingLinkListResponse,
  type PairingPreviewResult,
  type PendingVoiceprint,
  type PendingVoiceprintListResponse,
  type PluginConfigResponse,
  type PluginConfigUpdateResult,
  type PluginEffectiveState,
  type PluginInfo,
  type PluginLifecycleActionResult,
  type PluginPlanRequest,
  type PluginPlanResponse,
  type PluginsStatusResponseShape,
  type PluginUninstallResult,
  type PluginUpdateOptions,
  type PluginUpdateResult,
  type PrepareFeatureInput,
  type PrepareFeatureResponse,
  type ProjectBinding,
  type ProjectDetailResponse,
  type ProjectTurnReport,
  type ReportReceipt,
  type ProjectListResponse,
  type ProjectMergeReceipt,
  type ProjectOrganizeOutcome,
  type ProjectQueryInput,
  type ProjectRecord,
  type ProjectResolution,
  type ProjectSessionsQueryParams,
  type ProjectSessionsResponse,
  type ProjectTurnsQueryParams,
  type ProjectTurnsResponse,
  type RecordingAudioResult,
  type RecordingPrepareResponse,
  type UpdateInstallResponse,
  type UpdateStatusResponse,
  type RecordingSegmentsResponse,
  type RecordingStatus,
  type RecordingUploadHeaders,
  type RecordingUploadResult,
  type RegisterDeviceInput,
  type OAuthConsent,
  type OAuthClientList,
  type RegisterOAuthClientInput,
  type RegisterOAuthClientResult,
  type RemoveBindingResult,
  type RemoveDeviceResult,
  type RenderConnectionConfigInput,
  type RenderedClientConfig,
  type ResourceCheckInput,
  type ResourceCheckResult,
  type ResourceCatalogResponse,
  type ResourceDeleteResult,
  type ResourceDownloadInput,
  type ResourceDownloadResult,
  type ResourceInstallInput,
  type ResourceInstallResult,
  type ResourceJobsResponse,
  type ResourceListResponse,
  type ResourceRollbackResult,
  type ResolvePendingVoiceprintInput,
  type RespondHealthInput,
  type RestoreMemoryResult,
  type CloudSpeechDraft,
  type CommitmentReview,
  type CommitmentReviewsResponse,
  type GlossaryTerm,
  type OrganizeReviewResult,
  type PersonNote,
  type RecentFocusItem,
  type RecentFocusResponse,
  type RetranscribeRecordingInput,
  type RetranscribeRecordingResult,
  type RevertMemoryInput,
  type RotateTokenResult,
  type RuleEnvelope,
  type RulesBundle,
  type RulesResponse,
  type SaveAdvertisedUrlsResult,
  type TodoListResponse,
  type TodoMutationResult,
  type TodoQueryParams,
  type TokenCreateInput,
  type TokenCreateResult,
  type TokenListResponse,
  type TokenRevokeResult,
  type TranscriptionFailuresResponse,
  type TranscriptionRetryResult,
  type UpdateMemoryInput,
  type VoiceReviewState,
  type UpdateProjectInput,
  type UpdateRulesInput,
  type UpdateTodoInput,
  type UpdateTokenInput,
  type UpdateTokenResult,
  type VerifyBackupInput,
  type VoiceSampleReceipt,
  type VoiceSampleText,
  type VoiceprintStatus,
  type WatchlistResponse,
} from "./types.ts";

export class StaleTargetResponseError extends Error {
  readonly targetId: string;

  constructor(targetId: string) {
    super(`Discarded stale response from target "${targetId}"`);
    this.name = "StaleTargetResponseError";
    this.targetId = targetId;
  }
}

export interface ParsedPairingLink {
  baseUrl: string;
  secret: string;
  sanitizedUrl: string;
}

/**
 * Safely parses a one-time `#pair=<secret>` URL or bare hash fragment without
 * throwing raw secrets into error messages or allowing unsafe URL schemes.
 */
export function parsePairingLink(
  rawInput: string,
  fallbackBaseUrl?: string,
): ParsedPairingLink | null {
  const trimmed = rawInput.trim();
  if (!trimmed) return null;

  let candidateUrl = trimmed;
  if (trimmed.startsWith("#pair=") || trimmed.startsWith("pair=")) {
    const base = (fallbackBaseUrl || "").trim();
    if (!base) return null;
    const hash = trimmed.startsWith("#") ? trimmed : `#${trimmed}`;
    candidateUrl = `${base.replace(/\/+$/, "")}/${hash}`;
  }

  let parsed: URL;
  try {
    parsed = new URL(candidateUrl);
  } catch {
    return null;
  }

  if (!backendAddressKind(candidateUrl.split("#", 1)[0])) return null;

  const hash = parsed.hash.startsWith("#") ? parsed.hash.slice(1) : parsed.hash;
  if (!hash) return null;

  let secret = "";
  for (const part of hash.split("&")) {
    const eq = part.indexOf("=");
    if (eq < 0) continue;
    const key = part.slice(0, eq);
    if (key !== "pair") continue;
    try {
      secret = decodeURIComponent(part.slice(eq + 1)).trim();
    } catch {
      return null;
    }
    break;
  }
  if (!secret || /\s/.test(secret) || secret.length < 8) return null;

  const baseUrl = `${parsed.origin}${parsed.pathname}`.replace(/\/+$/, "").replace(/\/(?:record|mobile)$/i, "");
  return {
    baseUrl: baseUrl || parsed.origin,
    secret,
    sanitizedUrl: `${parsed.origin}${parsed.pathname}${parsed.search}`,
  };
}

export function isPluginDisabled(plugin: PluginInfo | null | undefined): boolean {
  if (!plugin) return true;
  if (plugin.enabled === false) return true;
  if (plugin.selected === false && plugin.enabled === undefined) return true;
  if (plugin.state === "off") return true;
  return false;
}

export function isPluginLowPowerPaused(
  plugin: PluginInfo | null | undefined,
  lowPower = false,
): boolean {
  if (!plugin || isPluginDisabled(plugin)) return false;
  if (plugin.low_power_paused === true || plugin.state === "low_power_paused") return true;
  return lowPower && plugin.worker === true && (plugin.running_workers ?? 0) === 0;
}

export function isPluginRunning(
  plugin: PluginInfo | null | undefined,
  lowPower = false,
): boolean {
  if (!plugin || isPluginDisabled(plugin) || isPluginLowPowerPaused(plugin, lowPower)) return false;
  if (plugin.restart_required === true || plugin.state === "restart_required") return false;
  if (plugin.state === "error" || plugin.state === "degraded") return false;
  if ((plugin.running_workers ?? 0) > 0) return true;
  if (plugin.state === "running") return true;
  return plugin.loaded === true && plugin.worker === true && !plugin.last_error;
}

export function classifyPluginState(
  plugin: PluginInfo | null | undefined,
  options: { lowPower?: boolean } = {},
): PluginEffectiveState {
  if (!plugin) return "disabled";
  const lowPower = options.lowPower === true;

  if (isPluginDisabled(plugin)) {
    return "disabled";
  }
  if (plugin.restart_required === true || plugin.state === "restart_required") {
    return "restart_required";
  }
  if (
    plugin.state === "error" ||
    plugin.state === "degraded" ||
    plugin.stop_failed === true ||
    Boolean(plugin.last_error) ||
    Boolean(plugin.lifecycle?.last_error)
  ) {
    return "error";
  }
  if (isPluginLowPowerPaused(plugin, lowPower)) {
    return "low_power_paused";
  }
  if (plugin.state === "missing_runtime" || plugin.installed === false) {
    return "missing_runtime";
  }
  if (plugin.state === "unconfigured" || plugin.configured === false) {
    return "unconfigured";
  }
  if (isPluginRunning(plugin, lowPower)) {
    return "running";
  }
  return "standby";
}

export interface PluginStateSummary {
  effectiveState: PluginEffectiveState;
  desiredEnabled: boolean;
  installed: boolean;
  loaded: boolean;
  runningWorkers: number;
  lowPowerPaused: boolean;
  restartRequired: boolean;
  lastError: string;
}

export function summarizePluginState(
  plugin: PluginInfo,
  options: { lowPower?: boolean } = {},
): PluginStateSummary {
  const effectiveState = classifyPluginState(plugin, options);
  const lastError = plugin.last_error || plugin.lifecycle?.last_error || "";
  return {
    effectiveState,
    desiredEnabled: !isPluginDisabled(plugin),
    installed: Boolean(plugin.installed),
    loaded: Boolean(plugin.loaded),
    runningWorkers: plugin.running_workers ?? (effectiveState === "running" ? 1 : 0),
    lowPowerPaused: effectiveState === "low_power_paused",
    restartRequired: effectiveState === "restart_required",
    lastError,
  };
}

export interface MemoBatonClientOptions {
  target: BackendTarget;
  requestAdapter: RequestAdapter;
  credentialStore: CredentialStore;
  langProvider?: () => string;
  onUnauthorized?: (err: ApiError, target: BackendTarget) => void;
  refreshToken?: (target: BackendTarget) => Promise<boolean> | boolean;
  cache?: TargetScopedCache<string, unknown>;
}

/** @deprecated Use MemoBatonClientOptions. */
export type MemophinClientOptions = MemoBatonClientOptions;

function principalKeyForToken(token: string): string {
  const trimmed = token.trim();
  if (!trimmed) return "anon";
  // Lightweight deterministic fingerprint so raw tokens are never used as cache keys.
  let h1 = 0x811c9dc5;
  for (let i = 0; i < trimmed.length; i += 1) {
    h1 ^= trimmed.charCodeAt(i);
    h1 = Math.imul(h1, 0x01000193);
  }
  return `tok_${(h1 >>> 0).toString(16)}`;
}

async function parseJsonObject(resp: RequestAdapterResponse): Promise<Record<string, unknown> | null> {
  if (resp.status === 204) return {};
  try {
    const data: unknown = await resp.json();
    if (data && typeof data === "object" && !Array.isArray(data)) {
      return data as Record<string, unknown>;
    }
    return null;
  } catch {
    return null;
  }
}

function buildQueryString(
  params?: object,
): string {
  if (!params) return "";
  const qs = new URLSearchParams();
  for (const [key, value] of Object.entries(params as Record<string, unknown>)) {
    if (value === undefined || value === null || value === "") continue;
    qs.set(key, String(value));
  }
  const encoded = qs.toString();
  return encoded ? `?${encoded}` : "";
}

function readBrandHeader(headers: Headers, suffix: "Error" | "Retry"): string | null {
  return (
    headers.get(`X-MemoBaton-${suffix}`) ??
    headers.get(`X-Memophin-${suffix}`) ??
    null
  );
}

function enrichErrorBody(
  body: Record<string, unknown> | null,
  headers: Headers,
): Record<string, unknown> {
  const enriched: Record<string, unknown> = body ? { ...body } : {};
  const errHeader = readBrandHeader(headers, "Error");
  if (!enriched.code && errHeader) {
    enriched.code = errHeader;
  }
  const retryHeader = readBrandHeader(headers, "Retry");
  if (typeof enriched.retry !== "boolean" && retryHeader !== null) {
    const normalized = retryHeader.trim().toLowerCase();
    if (normalized === "1" || normalized === "true") enriched.retry = true;
    else if (normalized === "0" || normalized === "false") enriched.retry = false;
  }
  return enriched;
}

export class MemoBatonClient {
  private target: BackendTarget;
  private readonly requestAdapter: RequestAdapter;
  private readonly credentialStore: CredentialStore;
  private readonly langProvider?: () => string;
  private readonly onUnauthorized?: (err: ApiError, target: BackendTarget) => void;
  private readonly refreshToken?: (target: BackendTarget) => Promise<boolean> | boolean;
  private readonly guard = new RequestGuard();
  private readonly cache: TargetScopedCache<string, unknown>;
  onDataWrite?: () => void;
  private sessionEpoch = 0;
  private grant?: string;
  private accessRevision = 0;
  private held = false;
  private readonly holdListeners = new Set<(held: boolean) => void>();

  onAccessHold(listener: (held: boolean) => void) {
    this.holdListeners.add(listener);
    if (this.held) listener(true);
    return () => { this.holdListeners.delete(listener); };
  }

  private holdAccess() {
    if (this.held) return;
    this.held = true;
    this.accessRevision++;
    this.windows = new WeakMap();
    this.invalidateTargetCache(this.target.id);
    for (const listener of this.holdListeners) listener(true);
  }

  // Only interactive sessions opt in. Background SDK clients can use narrower
  // grants that do not expose the permissions operation.
  bindAccess(identity: Parameters<typeof accessKey>[0]) {
    this.grant = accessKey(identity);
    this.held = false;
  }

  private retireAccess(epoch: number) {
    if (epoch !== this.sessionEpoch || !this.grant) return;
    this.holdAccess();
    const target = this.getTarget();
    this.invalidateTargetCache(target.id);
    this.invalidateSession();
    this.onUnauthorized?.(new ApiError(403, { code: "access_changed" }), target);
  }

  // A denied operation alone does not prove the whole session was revoked.
  // Never reuse an identity request started before the denial.
  async recheckAccess(): Promise<boolean> {
    const epoch = this.sessionEpoch;
    const revision = this.accessRevision;
    if (!this.grant) return false;
    const ctl = new AbortController();
    const timer = setTimeout(() => {
      ctl.abort();
      if (revision === this.accessRevision) this.retireAccess(epoch);
    }, 8000);
    try {
      const identity = await this.context<Parameters<typeof accessKey>[0]>("get_my_permissions", {}, ctl.signal);
      if (epoch !== this.sessionEpoch) return false;
      if (accessKey(identity) === this.grant) return true;
    } catch {
      // A grant that cannot be verified after a denial cannot protect cached data.
    } finally {
      clearTimeout(timer);
    }
    // A newer sensitive denial has its own live probe. An unrelated, stale
    // check must neither dismiss its shield nor discard a verified draft.
    if (revision === this.accessRevision) this.retireAccess(epoch);
    return false;
  }

  private sessionController = new AbortController();
  private readController = new AbortController();

  constructor(options: MemoBatonClientOptions) {
    this.target = { ...options.target };
    this.requestAdapter = options.requestAdapter;
    this.credentialStore = options.credentialStore;
    this.langProvider = options.langProvider;
    this.onUnauthorized = options.onUnauthorized;
    this.refreshToken = options.refreshToken;
    this.cache = options.cache ?? new TargetScopedCache<string, unknown>();
  }

  getTarget(): BackendTarget {
    return { ...this.target };
  }

  getCache(): TargetScopedCache<string, unknown> {
    return this.cache;
  }

  /**
   * Clears cached responses strictly for the given targetId across all principals.
   */
  invalidateTargetCache(targetId: string): void {
    this.cache.clearTarget(targetId);
  }

  getCurrentPrincipalKey(): string {
    return principalKeyForToken(this.credentialStore.get(this.target.credentialRef || this.target.id));
  }

  /**
   * Advances the session epoch and aborts every in-flight request (including
   * non-guard-tracked requests such as Ask, LLM configuration, and plugin toggles)
   * without canceling concurrent requests within the same active session.
   */
  invalidateSession(): void {
    this.grant = undefined;
    this.sessionEpoch += 1;
    this.sessionController.abort();
    this.sessionController = new AbortController();
    this.readController.abort();
    this.readController = new AbortController();
    this.guard.abort();
  }

  /**
   * Aborts all in-flight requests bound to the previous target and advances the
   * request generation and session epoch so delayed responses from the old target
   * or identity are dropped.
   */
  switchTarget(nextTarget: BackendTarget): void {
    this.invalidateSession();
    this.target = { ...nextTarget };
  }

  abortInFlight(): void {
    this.readController.abort();
    this.readController = new AbortController();
    this.guard.abort();
  }

  private buildHeaders(
    extra?: Record<string, string>,
    tokenOverride?: string,
  ): Record<string, string> {
    const headers: Record<string, string> = {};
    const lang = this.langProvider?.();
    if (lang) {
      headers["Accept-Language"] = lang;
    }
    if (extra) {
      Object.assign(headers, extra);
    }
    const token =
      tokenOverride ?? this.credentialStore.get(this.target.credentialRef || this.target.id);
    if (
      this.target.instanceId &&
      !headers["X-MemoBaton-Instance-Id"] &&
      !headers["X-Memophin-Instance-Id"]
    ) {
      headers["X-MemoBaton-Instance-Id"] = this.target.instanceId;
    }
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    return headers;
  }

  private async execute(
    method: string,
    path: string,
    options: {
      headers?: Record<string, string>;
      body?: BodyInit | Uint8Array | ArrayBuffer | Blob | string | null;
      signal?: AbortSignal;
      tokenOverride?: string;
      silentAuth?: boolean;
      allowRefresh?: boolean;
      credentials?: RequestCredentials;
      guardTracked?: boolean;
    } = {},
  ): Promise<{ resp: RequestAdapterResponse; targetSnapshot: BackendTarget; principalAtStart: string; isCurrent: () => boolean }> {
    const targetSnapshot = { ...this.target };
    const permissionProbe = path === "/api/context/get_my_permissions";
    if (this.held && !permissionProbe) throw new StaleTargetResponseError(targetSnapshot.id);
    let revision = this.accessRevision;
    const startEpoch = this.sessionEpoch;
    const guardGeneration = this.guard.currentGeneration;
    let principalAtStart = options.tokenOverride
      ? principalKeyForToken(options.tokenOverride)
      : this.getCurrentPrincipalKey();
    const sessionController = this.sessionController;
    const readController = options.guardTracked ? this.readController : null;

    const mergedController = new AbortController();
    const forwardAbort = () => {
      mergedController.abort();
    };
    if (
      sessionController.signal.aborted ||
      readController?.signal.aborted ||
      options.signal?.aborted
    ) {
      mergedController.abort();
    } else {
      sessionController.signal.addEventListener("abort", forwardAbort, { once: true });
      readController?.signal.addEventListener("abort", forwardAbort, { once: true });
      options.signal?.addEventListener("abort", forwardAbort, { once: true });
    }
    const cleanup = () => {
      sessionController.signal.removeEventListener("abort", forwardAbort);
      readController?.signal.removeEventListener("abort", forwardAbort);
      options.signal?.removeEventListener("abort", forwardAbort);
    };

    const signal = mergedController.signal;
    const currentPrincipal = () =>
      options.tokenOverride
        ? principalKeyForToken(options.tokenOverride)
        : this.getCurrentPrincipalKey();
    const isCurrent = () =>
      revision === this.accessRevision && startEpoch === this.sessionEpoch &&
      (!options.guardTracked || this.guard.currentGeneration === guardGeneration) &&
      this.target.id === targetSnapshot.id &&
      currentPrincipal() === principalAtStart &&
      !mergedController.signal.aborted;

    const doFetch = () =>
      this.requestAdapter.request({
        method,
        path,
        baseUrl: targetSnapshot.baseUrl,
        headers: this.buildHeaders(options.headers, options.tokenOverride),
        body: options.body,
        signal,
        credentials: options.credentials ?? (targetSnapshot.mode === "remote" ? "omit" : "same-origin"),
      });

    try {
      let resp = await doFetch();
      if (!isCurrent()) {
        throw new StaleTargetResponseError(targetSnapshot.id);
      }

      if (
        resp.status === 401 &&
        !options.tokenOverride &&
        options.allowRefresh !== false &&
        this.refreshToken
      ) {
        const refreshed = await this.refreshToken(targetSnapshot);
        if (
          startEpoch !== this.sessionEpoch ||
          (options.guardTracked && this.guard.currentGeneration !== guardGeneration) ||
          this.target.id !== targetSnapshot.id ||
          mergedController.signal.aborted
        ) {
          throw new StaleTargetResponseError(targetSnapshot.id);
        }
        if (refreshed) {
          principalAtStart = this.getCurrentPrincipalKey();
          resp = await doFetch();
          if (!isCurrent()) {
            throw new StaleTargetResponseError(targetSnapshot.id);
          }
        } else if (!isCurrent()) {
          throw new StaleTargetResponseError(targetSnapshot.id);
        }
      }

      if (this.grant && !options.silentAuth && options.tokenOverride === undefined) {
        if (resp.status === 403 && !permissionProbe) {
          // Shield sensitive evidence synchronously. Only this denied operation
          // can report its error afterwards. Older successful reads stay stale.
          const sensitive = /^\/api\/(segments|recordings|memories|todos|context)(?:[/?]|$)/.test(path);
          if (sensitive) {
            this.holdAccess();
            revision = this.accessRevision;
          }
          const verified = await this.recheckAccess();
          if (sensitive && verified && startEpoch === this.sessionEpoch && revision === this.accessRevision) {
            this.held = false;
            for (const listener of this.holdListeners) listener(false);
          }
        } else if (resp.status === 401 || resp.status === 403 ||
            (resp.status === 409 && resp.headers.get("X-MemoBaton-Error") === "instance_mismatch")) {
          this.retireAccess(startEpoch);
        }
        if (!isCurrent()) {
          void resp.body?.cancel().catch(() => {});
          throw new StaleTargetResponseError(targetSnapshot.id);
        }
      }
      // Context reads also use POST. Never invalidate on a read or on a failed write.
      if (resp.ok && isCurrent() && method !== "GET" &&
          !/^\/api\/(context\/(get_|list_|recall|search|query_facts|memory_history|plan_components)|admin\/rules\/check)/.test(path))
        this.onDataWrite?.();
      return { resp, targetSnapshot, principalAtStart, isCurrent };
    } finally {
      cleanup();
    }
  }

  private async requestJson<T>(
    method: string,
    path: string,
    options: {
      headers?: Record<string, string>;
      body?: BodyInit | Uint8Array | ArrayBuffer | Blob | string | null;
      signal?: AbortSignal;
      tokenOverride?: string;
      silentAuth?: boolean;
      allowRefresh?: boolean;
      guardTracked?: boolean;
      credentials?: RequestCredentials;
      cacheKey?: string;
    } = {},
  ): Promise<T> {
    const { resp, targetSnapshot, principalAtStart, isCurrent } = await this.execute(method, path, options);
    const data = await parseJsonObject(resp);
    if (!isCurrent()) {
      throw new StaleTargetResponseError(targetSnapshot.id);
    }

    if (resp.status === 401) {
      const err = new ApiError(401, enrichErrorBody(data, resp.headers));
      if (!options.silentAuth && !options.tokenOverride) {
        this.onUnauthorized?.(err, targetSnapshot);
      }
      throw err;
    }

    if (!resp.ok) {
      throw new ApiError(resp.status, enrichErrorBody(data, resp.headers));
    }

    const result = (data ?? {}) as T;
    if (options.cacheKey) {
      this.cache.set(targetSnapshot.id, principalAtStart, options.cacheKey, result);
    }
    return result;
  }

  /** Bootstrap a new target without passing an existing bearer token. */
  async getInstance(signal?: AbortSignal): Promise<{ instance_id: string }> {
    return this.requestJson("GET", "/api/instance", {
      signal, tokenOverride: "", allowRefresh: false, credentials: "omit", silentAuth: true,
    });
  }

  async getStatus(signal?: AbortSignal): Promise<Record<string, unknown>> {
    return this.requestJson<Record<string, unknown>>("GET", "/api/status", {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      cacheKey: "status",
    });
  }

  renameHub(name: string) {
    return this.requestWriteJson<{ hub_name: string }>("POST", "/api/admin/hub-name", { name });
  }

  async getCoreStatus(signal?: AbortSignal): Promise<CoreStatusResponse> {
    return this.requestJson<CoreStatusResponse>("GET", "/api/core/status", {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      cacheKey: "core_status",
    });
  }

  async getPlugins(
    signal?: AbortSignal,
    options: { independent?: boolean } = {},
  ): Promise<PluginsStatusResponseShape> {
    return this.requestJson<PluginsStatusResponseShape>("GET", "/api/admin/plugins", {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: !options.independent,
      cacheKey: "plugins",
    });
  }

  async enablePlugin(
    id: string,
    body: { narrators?: string[]; [key: string]: unknown } = {},
  ): Promise<PluginLifecycleActionResult> {
    return this.requestJson<PluginLifecycleActionResult>(
      "POST",
      `/api/admin/plugins/${encodeURIComponent(id)}/enable`,
      {
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-MemoBaton-Admin": "1",
        },
        body: JSON.stringify(body),
        guardTracked: false,
      },
    );
  }

  async disablePlugin(id: string): Promise<PluginLifecycleActionResult> {
    return this.requestJson<PluginLifecycleActionResult>(
      "POST",
      `/api/admin/plugins/${encodeURIComponent(id)}/disable`,
      {
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-MemoBaton-Admin": "1",
        },
        body: JSON.stringify({}),
        guardTracked: false,
      },
    );
  }

  async uninstallPlugin(id: string, dryRun = true): Promise<PluginUninstallResult> {
    return this.requestJson<PluginUninstallResult>(
      "POST",
      `/api/admin/plugins/${encodeURIComponent(id)}/uninstall`,
      {
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-MemoBaton-Admin": "1",
        },
        body: JSON.stringify({ dry_run: dryRun }),
        guardTracked: false,
      },
    );
  }

  async updatePlugin(
    id: string,
    opts: PluginUpdateOptions = {},
  ): Promise<PluginUpdateResult> {
    const checkOnly = opts.checkOnly ?? opts.check_only ?? false;
    const payload: Record<string, unknown> = { ...opts, check_only: checkOnly };
    delete payload.checkOnly;
    return this.requestJson<PluginUpdateResult>(
      "POST",
      `/api/admin/plugins/${encodeURIComponent(id)}/update`,
      {
        headers: {
          Accept: "application/json",
          "Content-Type": "application/json",
          "X-MemoBaton-Admin": "1",
        },
        body: JSON.stringify(payload),
        guardTracked: false,
      },
    );
  }

  async getSettings(signal?: AbortSignal): Promise<Record<string, unknown>> {
    return this.requestJson<Record<string, unknown>>("GET", "/api/admin/settings", {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      cacheKey: "settings",
    });
  }

  async getOrganizeQueue(signal?: AbortSignal): Promise<OrganizeQueueStatus> {
    return this.requestJson<OrganizeQueueStatus>("GET", "/api/admin/organize", {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      cacheKey: "organize_queue",
    });
  }

  async ask(
    question: string,
    history?: AskHistoryItem[],
    signal?: AbortSignal,
  ): Promise<AskResponse> {
    const payload: Record<string, unknown> = { question };
    if (history && history.length > 0) {
      payload.history = history;
    }
    return this.requestJson<AskResponse>("POST", "/api/admin/ask", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(payload),
      signal,
      guardTracked: false,
    });
  }

  async getLlmStatus(signal?: AbortSignal): Promise<LlmStatusResponse> {
    return this.requestReadJson<LlmStatusResponse>("/api/admin/llm", signal);
  }

  async configureLlm(input: LlmConfigInput): Promise<LlmConfigResult> {
    return this.requestJson<LlmConfigResult>("POST", "/api/admin/llm", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(input),
      guardTracked: false,
    });
  }

  async disableLlm(slot?: "primary" | "backup"): Promise<LlmConfigResult> {
    return this.requestJson<LlmConfigResult>("POST", "/api/admin/llm/disable", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(slot ? { slot } : {}),
      guardTracked: false,
    });
  }

  listCloudSpeechModels(input: CloudSpeechDraft, signal?: AbortSignal): Promise<{ models: string[] }> {
    return this.requestWriteJson("POST", "/api/admin/cloud-speech/models", input, signal);
  }

  testCloudSpeech(input: CloudSpeechDraft & { model: string }, signal?: AbortSignal): Promise<{ text: string }> {
    return this.requestWriteJson("POST", "/api/admin/cloud-speech/test", input, signal);
  }

  async listLlmModels(input: LlmConfigInput, signal?: AbortSignal): Promise<{ models: string[] }> {
    return this.requestWriteJson("POST", "/api/admin/llm/models", input, signal);
  }

  async testLlm(input?: Partial<LlmConfigInput>): Promise<LlmTestResult> {
    return this.requestJson<LlmTestResult>("POST", "/api/admin/llm/test", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(input ?? {}),
      guardTracked: false,
    });
  }

  async triggerOrganize(opts?: { async?: boolean; memory_id?: number; rebuild_voice?: boolean }): Promise<OrganizeTriggerResult> {
    return this.requestJson<OrganizeTriggerResult>("POST", "/api/admin/organize", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(opts ?? {}),
      guardTracked: false,
    });
  }

  async createToken(input: TokenCreateInput): Promise<TokenCreateResult> {
    return this.requestJson<TokenCreateResult>("POST", "/api/admin/tokens", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(input),
      guardTracked: false,
    });
  }

  async createRecordingPairingToken(name?: string): Promise<TokenCreateResult> {
    return this.requestJson<TokenCreateResult>("POST", "/api/admin/recorders/pair", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
      },
      body: JSON.stringify(name ? { name } : {}),
      guardTracked: false,
    });
  }

  // -------------------------------------------------------------------------
  // One-Time Cross-Device Pairing Links
  // -------------------------------------------------------------------------

  async createPairingLink(
    input: PairingLinkCreateInput,
  ): Promise<PairingLinkCreateResult> {
    return this.requestWriteJson<PairingLinkCreateResult>(
      "POST",
      "/api/admin/pairing-links",
      input,
    );
  }

  async listPairingLinks(
    signal?: AbortSignal,
  ): Promise<PairingLinkListResponse> {
    return this.requestReadJson<PairingLinkListResponse>(
      "/api/admin/pairing-links",
      signal,
    );
  }

  async cancelPairingLink(id: string): Promise<PairingLinkCancelResult> {
    return this.requestWriteJson<PairingLinkCancelResult>(
      "DELETE",
      `/api/admin/pairing-links/${encodeURIComponent(id)}`,
    );
  }

  /**
   * Previews a one-time pairing secret without consuming it or attaching any
   * existing bearer token/cookies. Always sends the secret in a header so it
   * never appears in URL query logs.
   */
  async previewPairingLink(
    secret: string,
    signal?: AbortSignal,
  ): Promise<PairingPreviewResult> {
    return this.requestJson<PairingPreviewResult>("GET", "/api/pair/preview", {
      headers: {
        Accept: "application/json",
        "X-MemoBaton-Pair-Secret": secret.trim(),
      },
      tokenOverride: "",
      allowRefresh: false,
      credentials: "omit",
      silentAuth: true,
      guardTracked: false,
      signal,
    });
  }

  /**
   * Atomically claims a one-time pairing secret and returns a fresh revocable
   * token. Never attaches an existing bearer token or cookies.
   */
  async claimPairingLink(
    input: PairingClaimInput,
    signal?: AbortSignal,
  ): Promise<PairingClaimResult> {
    return this.requestJson<PairingClaimResult>("POST", "/api/pair/claim", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/json",
      },
      body: JSON.stringify(input),
      tokenOverride: "",
      allowRefresh: false,
      credentials: "omit",
      silentAuth: true,
      guardTracked: false,
      signal,
    });
  }

  // -------------------------------------------------------------------------
  // Feature & Model Resource Packs Lifecycle
  // -------------------------------------------------------------------------

  async listResources(signal?: AbortSignal): Promise<ResourceListResponse> {
    return this.requestReadJson<ResourceListResponse>(
      "/api/admin/resources",
      signal,
    );
  }

  async checkResource(
    input: ResourceCheckInput,
    signal?: AbortSignal,
  ): Promise<ResourceCheckResult> {
    return this.requestWriteJson<ResourceCheckResult>(
      "POST",
      "/api/admin/resources/check",
      input,
      signal,
    );
  }

  async installResource(
    input: ResourceInstallInput,
    signal?: AbortSignal,
  ): Promise<ResourceInstallResult> {
    return this.requestWriteJson<ResourceInstallResult>(
      "POST",
      "/api/admin/resources/install",
      input,
      signal,
    );
  }

  async downloadResource(
    input: ResourceDownloadInput,
    signal?: AbortSignal,
  ): Promise<ResourceDownloadResult> {
    return this.requestWriteJson<ResourceDownloadResult>(
      "POST",
      "/api/admin/resources/download",
      input,
      signal,
    );
  }

  async rollbackResource(id: string): Promise<ResourceRollbackResult> {
    return this.requestWriteJson<ResourceRollbackResult>(
      "POST",
      `/api/admin/resources/${encodeURIComponent(id)}/rollback`,
      {},
    );
  }

  async deleteResource(
    id: string,
    version: string,
  ): Promise<ResourceDeleteResult> {
    return this.requestWriteJson<ResourceDeleteResult>(
      "DELETE",
      `/api/admin/resources/${encodeURIComponent(id)}/${encodeURIComponent(version)}`,
    );
  }

  private requestWriteJson<T>(
    method: string,
    path: string,
    body?: unknown,
    signal?: AbortSignal,
  ): Promise<T> {
    const hasBody = body !== undefined;
    const headers: Record<string, string> = {
      Accept: "application/json",
      "X-MemoBaton-Admin": "1",
    };
    if (hasBody) {
      headers["Content-Type"] = "application/json";
    }
    return this.requestJson<T>(method, path, {
      headers,
      body: hasBody ? JSON.stringify(body) : undefined,
      signal,
      guardTracked: false,
    });
  }

  private requestReadJson<T>(
    path: string,
    signal?: AbortSignal,
    cacheKey?: string,
  ): Promise<T> {
    return this.requestJson<T>("GET", path, {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: false,
      cacheKey,
    });
  }

  /** Same authorized domain operations as MCP and Skill, independent of those plugins. */
  async context<T = Record<string, unknown>>(
    operation: ContextOperation,
    args: Record<string, unknown> = {},
    signal?: AbortSignal,
  ): Promise<T> {
    return this.requestJson<T>("POST", `/api/context/${operation}`, {
      headers: { "Content-Type": "application/json", Accept: "application/json" },
      body: JSON.stringify(args),
      guardTracked: false,
      signal,
    });
  }

  // -------------------------------------------------------------------------
  // Projects, Progress & Turns
  // -------------------------------------------------------------------------

  async listProjects(
    params?: { include_merged?: boolean },
    signal?: AbortSignal,
  ): Promise<ProjectListResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<ProjectListResponse>(`/api/projects${qs}`, signal, `projects:${qs}`);
  }

  async createProject(input: CreateProjectInput): Promise<ProjectRecord> {
    return this.requestWriteJson<ProjectRecord>("POST", "/api/projects", input);
  }

  /** Save authorized public progress before optional work. Link formal tasks separately. */
  async reportProjectTurn(input: ProjectTurnReport, signal?: AbortSignal): Promise<ReportReceipt> {
    const { project_id, session_id, message_id, occurred_at, known_policy_version, turn } = input;
    if (![project_id, session_id, message_id].every(id => typeof id === "string" && id.trim())) {
      throw new Error("Missing project, session or message ID");
    }
    const receipt = await this.context<ReportReceipt>("report", {
      project_id, session_id, message_id, occurred_at, known_policy_version,
      turn: { user: turn.user, reply: turn.reply, source: turn.source },
    }, signal);
    if (receipt?.ok !== true || typeof receipt.material_id !== "string" || !receipt.material_id.trim()) {
      throw new Error("Unconfirmed report: missing persistence receipt");
    }
    return receipt;
  }

  async getProject(
    id: string,
    params?: { recent_limit?: number; agent?: string; session_id?: string },
    signal?: AbortSignal,
  ): Promise<ProjectDetailResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<ProjectDetailResponse>(
      `/api/projects/${encodeURIComponent(id)}${qs}`,
      signal,
      `project:${id}:${qs}`,
    );
  }

  async getProjectSessions(
    projectId: string,
    params?: ProjectSessionsQueryParams,
    signal?: AbortSignal,
  ): Promise<ProjectSessionsResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<ProjectSessionsResponse>(
      `/api/projects/${encodeURIComponent(projectId)}/sessions${qs}`,
      signal,
      `project_sessions:${projectId}:${qs}`,
    );
  }

  async updateProject(id: string, input: UpdateProjectInput): Promise<ProjectRecord> {
    return this.requestWriteJson<ProjectRecord>(
      "PATCH",
      `/api/projects/${encodeURIComponent(id)}`,
      input,
    );
  }

  async addProjectBinding(
    projectId: string,
    input: AddProjectBindingInput,
  ): Promise<ProjectBinding> {
    return this.requestWriteJson<ProjectBinding>(
      "POST",
      `/api/projects/${encodeURIComponent(projectId)}/bindings`,
      input,
    );
  }

  async removeProjectBinding(
    projectId: string,
    bindingId: number | string,
  ): Promise<RemoveBindingResult> {
    return this.requestWriteJson<RemoveBindingResult>(
      "DELETE",
      `/api/projects/${encodeURIComponent(projectId)}/bindings/${encodeURIComponent(String(bindingId))}`,
    );
  }

  async resolveProject(
    query: ProjectQueryInput,
    signal?: AbortSignal,
  ): Promise<ProjectResolution> {
    return this.requestJson<ProjectResolution>("POST", "/api/projects/resolve", {
      headers: { Accept: "application/json", "Content-Type": "application/json" },
      body: JSON.stringify(query),
      guardTracked: false,
      signal,
    });
  }

  async mergeProjects(input: MergeProjectsInput): Promise<ProjectMergeReceipt> {
    return this.requestWriteJson<ProjectMergeReceipt>("POST", "/api/projects/merge", input);
  }

  async undoProjectMerge(mergeId: number | string): Promise<ProjectMergeReceipt> {
    return this.requestWriteJson<ProjectMergeReceipt>(
      "POST",
      `/api/projects/merges/${encodeURIComponent(String(mergeId))}/undo`,
      {},
    );
  }

  async getProjectTurns(
    projectId: string,
    params?: ProjectTurnsQueryParams,
    signal?: AbortSignal,
  ): Promise<ProjectTurnsResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<ProjectTurnsResponse>(
      `/api/projects/${encodeURIComponent(projectId)}/turns${qs}`,
      signal,
    );
  }

  async organizeProject(
    projectId: string,
    opts: { force_rebuild?: boolean } = {},
  ): Promise<ProjectOrganizeOutcome> {
    return this.requestWriteJson<ProjectOrganizeOutcome>(
      "POST",
      `/api/projects/${encodeURIComponent(projectId)}/organize`,
      opts,
    );
  }

  // -------------------------------------------------------------------------
  // Todos (shared with project progress)
  // -------------------------------------------------------------------------

  async listTodos(
    params?: TodoQueryParams,
    signal?: AbortSignal,
  ): Promise<TodoListResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<TodoListResponse>(`/api/todos${qs}`, signal, `todos:${qs}`);
  }

  async reviewTodoSuggestion(
    id: string,
    action: "confirm" | "ignore",
    options?: { title?: string; project_id?: string },
  ) {
    return this.requestWriteJson<{ ok: true; todo_id: string | null; project_id?: string | null }>(
      "POST", "/api/todos/suggestions",
      action === "confirm"
        ? { id, action, title: options?.title, project_id: options?.project_id }
        : { id, action },
    );
  }

  async createTodo(input: CreateTodoInput): Promise<TodoMutationResult> {
    return this.requestWriteJson<TodoMutationResult>("POST", "/api/todos", input);
  }

  async updateTodo(id: string, input: UpdateTodoInput): Promise<TodoMutationResult> {
    return this.requestWriteJson<TodoMutationResult>(
      "PATCH",
      `/api/todos/${encodeURIComponent(id)}`,
      input,
    );
  }

  // -------------------------------------------------------------------------
  // Memories CRUD & Restore
  // -------------------------------------------------------------------------

  async getMemory(
    id: string | number,
    signal?: AbortSignal,
  ): Promise<MemoryDetailResponse> {
    return this.requestReadJson<MemoryDetailResponse>(
      `/api/memories/${encodeURIComponent(String(id))}`,
      signal,
    );
  }

  async getVoiceReview(id: string, signal?: AbortSignal) {
    return this.requestReadJson<VoiceReviewState>(
      `/api/memories/${encodeURIComponent(id)}/voice-review`, signal,
    );
  }

  async shareScene(id: string, input: {
    project_id: string; project_name: string; expected_summary: string; text: string; confirmed: true;
  }, bound: { instance: string; principal: string }) {
    if (!bound.instance || this.target.instanceId !== bound.instance || this.getCurrentPrincipalKey() !== bound.principal)
      throw new StaleTargetResponseError(this.target.id);
    const { project_id, project_name, expected_summary, text, confirmed } = input;
    return this.requestJson<{ ok: true; duplicate: boolean; project_id: string; material_id: string }>(
      "POST", `/api/memories/${encodeURIComponent(id)}/share`, {
        headers: { "X-MemoBaton-Admin": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ project_id, project_name, expected_summary, text, confirmed }),
        guardTracked: false, allowRefresh: false,
      },
    );
  }

  async reviewVoiceSummary(id: string, input: { version: number; text: string; reviewed_transcript: true }) {
    return this.requestWriteJson<{ ok: true; version: number }>(
      "POST", `/api/memories/${encodeURIComponent(id)}/voice-review`,
      { version: input.version, text: input.text, reviewed_transcript: input.reviewed_transcript },
    );
  }

  async updateMemory(
    id: string | number,
    input: UpdateMemoryInput,
  ): Promise<Record<string, unknown>> {
    return this.requestWriteJson<Record<string, unknown>>(
      "PATCH",
      `/api/memories/${encodeURIComponent(String(id))}`,
      input,
    );
  }

  async deleteMemory(
    id: string | number,
    input: { reason?: string; permanent?: boolean } = {},
  ): Promise<DeleteMemoryResult> {
    return this.requestWriteJson<DeleteMemoryResult>(
      "DELETE",
      `/api/memories/${encodeURIComponent(String(id))}`,
      input,
    );
  }

  async deleteAgentSession(input: {
    project_id?: string | null;
    agent: string;
    session_id?: string;
    material_id?: string;
  }): Promise<{ ok: true; deleted: number }> {
    return this.requestWriteJson<{ ok: true; deleted: number }>(
      "POST",
      "/api/admin/conversations/delete",
      input,
    );
  }

  async restoreMemory(id: string | number): Promise<RestoreMemoryResult> {
    return this.requestWriteJson<RestoreMemoryResult>(
      "POST",
      `/api/memories/${encodeURIComponent(String(id))}/restore`,
      {},
    );
  }

  async getMemoryHistory(
    id: string | number,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>> {
    return this.requestReadJson<Record<string, unknown>>(
      `/api/memories/${encodeURIComponent(String(id))}/history`,
      signal,
    );
  }

  async revertMemory(
    id: string | number,
    input: RevertMemoryInput,
  ): Promise<Record<string, unknown>> {
    return this.requestWriteJson<Record<string, unknown>>(
      "POST",
      `/api/memories/${encodeURIComponent(String(id))}/revert`,
      input,
    );
  }

  // -------------------------------------------------------------------------
  // Low Power / Plugin Config & Planning / Semantic Reindex / Settings
  // -------------------------------------------------------------------------

  async setLowPower(lowPower: boolean): Promise<LowPowerStatus> {
    return this.requestWriteJson<LowPowerStatus>("POST", "/api/core/low_power", {
      low_power: lowPower,
    });
  }

  async getPluginConfig(
    id: string,
    signal?: AbortSignal,
  ): Promise<PluginConfigResponse> {
    return this.requestReadJson<PluginConfigResponse>(
      `/api/admin/plugins/${encodeURIComponent(id)}/config`,
      signal,
    );
  }

  async setPluginConfig(
    id: string,
    config: Record<string, unknown>,
  ): Promise<PluginConfigUpdateResult> {
    return this.requestWriteJson<PluginConfigUpdateResult>(
      "PUT",
      `/api/admin/plugins/${encodeURIComponent(id)}/config`,
      config,
    );
  }

  async planPlugins(input: PluginPlanRequest = {}): Promise<PluginPlanResponse> {
    return this.requestWriteJson<PluginPlanResponse>("POST", "/api/admin/plugins/plan", input);
  }

  async planComponents(input: PluginPlanRequest = {}): Promise<PluginPlanResponse> {
    return this.planPlugins(input);
  }

  async reindexSemantic(): Promise<IndexBatchReport> {
    return this.requestWriteJson<IndexBatchReport>("POST", "/api/admin/semantic/reindex", {});
  }

  async updateSettings(patch: Record<string, unknown>): Promise<Record<string, unknown>> {
    return this.requestWriteJson<Record<string, unknown>>("PUT", "/api/admin/settings", patch);
  }

  // -------------------------------------------------------------------------
  // Rules / Health / Audit / Listening / Devices / Voiceprint
  // -------------------------------------------------------------------------

  async getRules(
    params?: { history?: boolean; limit?: number },
    signal?: AbortSignal,
  ): Promise<RulesResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<RulesResponse>(`/api/admin/rules${qs}`, signal);
  }

  /** With no file, explicitly request the backend's configured signed feed. */
  async checkRuleUpdate(file?: RuleEnvelope, signal?: AbortSignal): Promise<RuleEnvelope> {
    return this.requestWriteJson<RuleEnvelope>("POST", "/api/admin/rules/check", file === undefined ? { configured: {} } : { file }, signal);
  }

  async checkAutomaticRuleUpdate(signal?: AbortSignal): Promise<RuleEnvelope | null> {
    const file = await this.requestWriteJson<RuleEnvelope>("POST", "/api/admin/rules/check", { automatic: {} }, signal);
    // requestJson normalizes a JSON null response to an empty object.
    return file.payload ? file : null;
  }

  async checkOfficialRuleUpdate(signal?: AbortSignal): Promise<RuleEnvelope> {
    return this.requestWriteJson("POST", "/api/admin/rules/check", { official: {} }, signal);
  }

  async updateRules(input: UpdateRulesInput): Promise<RulesBundle> {
    return this.requestWriteJson<RulesBundle>("PUT", "/api/admin/rules", input);
  }

  async getHealth(
    params?: { include_resolved?: boolean },
    signal?: AbortSignal,
  ): Promise<HealthResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<HealthResponse>(`/api/admin/health${qs}`, signal);
  }

  async respondHealth(id: string, input: RespondHealthInput): Promise<HealthAlert> {
    return this.requestWriteJson<HealthAlert>(
      "POST",
      `/api/admin/health/${encodeURIComponent(id)}/respond`,
      input,
    );
  }

  async getAuditLog(
    params?: { limit?: number; offset?: number },
    signal?: AbortSignal,
  ): Promise<AuditLogResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<AuditLogResponse>(`/api/admin/audit${qs}`, signal);
  }

  async listIntakeSources(signal?: AbortSignal) {
    return this.requestReadJson<{ items: { name: string; label: string; local: boolean; paused: boolean }[] }>(
      "/api/admin/listening/sources", signal,
    );
  }

  async setIntakePaused(name: string, paused: boolean) {
    return this.requestWriteJson<{ paused: boolean }>("POST", "/api/admin/listening/sources", { name, paused });
  }

  async setListeningPaused(paused: boolean, reason?: string): Promise<ListeningStatus> {
    const payload: Record<string, unknown> = { paused };
    if (reason !== undefined) {
      payload.reason = reason;
    }
    return this.requestWriteJson<ListeningStatus>("POST", "/api/admin/listening/pause", payload);
  }

  async listDevices(signal?: AbortSignal): Promise<DeviceListResponse> {
    return this.requestReadJson<DeviceListResponse>("/api/admin/devices", signal);
  }

  async registerDevice(input: RegisterDeviceInput): Promise<DeviceRecord> {
    return this.requestWriteJson<DeviceRecord>("POST", "/api/admin/devices", input);
  }

  async renameDevice(id: string, name: string): Promise<DeviceRecord> {
    return this.requestWriteJson<DeviceRecord>(
      "PATCH",
      `/api/admin/devices/${encodeURIComponent(id)}`,
      { name },
    );
  }

  async removeDevice(id: string): Promise<RemoveDeviceResult> {
    return this.requestWriteJson<RemoveDeviceResult>(
      "DELETE",
      `/api/admin/devices/${encodeURIComponent(id)}`,
    );
  }

  async getVoiceprintStatus(signal?: AbortSignal): Promise<VoiceprintStatus> {
    return this.requestReadJson<VoiceprintStatus>("/api/admin/voiceprint", signal);
  }

  async forgetVoiceprint(idOrLabel: string): Promise<ForgetVoiceprintResult> {
    return this.requestWriteJson<ForgetVoiceprintResult>("POST", "/api/admin/voiceprint/forget", {
      id_or_label: idOrLabel,
    });
  }

  async getSampleProfiles(signal?: AbortSignal) {
    return this.requestReadJson<{ available: boolean; profiles: { id: string; label: string }[] }>(
      "/api/recordings/voice-sample/profiles", signal,
    );
  }

  async listPendingVoiceprints(
    params?: { include_resolved?: boolean; sample_id?: string },
    signal?: AbortSignal,
  ): Promise<PendingVoiceprintListResponse> {
    const qs = buildQueryString(params);
    return this.requestReadJson<PendingVoiceprintListResponse>(
      `/api/admin/voiceprint/pending${qs}`,
      signal,
    );
  }

  async fetchPendingVoiceprintAudio(id: string, signal?: AbortSignal): Promise<Blob> {
    return this.fetchVoiceprintAudio("pending", id, signal);
  }

  async fetchVoiceprintProfileAudio(id: string, signal?: AbortSignal): Promise<Blob> {
    return this.fetchVoiceprintAudio("profiles", id, signal);
  }

  private async fetchVoiceprintAudio(
    collection: "pending" | "profiles",
    id: string,
    signal?: AbortSignal,
  ): Promise<Blob> {
    if (!id.trim() || id === "." || id === "..") {
      throw new ApiError(400, { code: "invalid_input" });
    }
    const { resp, targetSnapshot, isCurrent } = await this.execute(
      "GET",
      `/api/admin/voiceprint/${collection}/${encodeURIComponent(id)}/audio`,
      { headers: { Accept: "audio/wav, application/json" }, signal },
    );
    if (!resp.ok) {
      const data = await parseJsonObject(resp);
      if (!isCurrent() || signal?.aborted) throw new StaleTargetResponseError(targetSnapshot.id);
      const err = new ApiError(resp.status, enrichErrorBody(data, resp.headers));
      if (resp.status === 401) this.onUnauthorized?.(err, targetSnapshot);
      throw err;
    }
    if (resp.status !== 200 || !/^audio\/wav(?:;|$)/i.test(resp.headers.get("content-type") || "")) {
      throw new ApiError(502, { code: "invalid_audio_response", retry: false });
    }
    const blob = await resp.blob();
    if (!isCurrent() || signal?.aborted) throw new StaleTargetResponseError(targetSnapshot.id);
    return blob;
  }

  async resolvePendingVoiceprint(
    id: string,
    input: ResolvePendingVoiceprintInput,
  ): Promise<PendingVoiceprint> {
    return this.requestWriteJson<PendingVoiceprint>(
      "POST",
      `/api/admin/voiceprint/pending/${encodeURIComponent(id)}`,
      input,
    );
  }

  async getTranscriptionFailures(
    signal?: AbortSignal,
  ): Promise<TranscriptionFailuresResponse> {
    return this.requestReadJson<TranscriptionFailuresResponse>(
      "/api/admin/transcription/failures",
      signal,
    );
  }

  async retryTranscription(
    id: number | string,
  ): Promise<TranscriptionRetryResult> {
    return this.requestWriteJson<TranscriptionRetryResult>(
      "POST",
      `/api/admin/transcription/${encodeURIComponent(String(id))}/retry`,
      {},
    );
  }

  // -------------------------------------------------------------------------
  // Connections / Tokens / OAuth / Agent Policy & Activity
  // -------------------------------------------------------------------------

  async listTokens(signal?: AbortSignal): Promise<TokenListResponse> {
    return this.requestReadJson<TokenListResponse>("/api/admin/tokens", signal);
  }

  async revokeToken(name: string): Promise<TokenRevokeResult> {
    return this.requestWriteJson<TokenRevokeResult>("POST", "/api/admin/tokens/revoke", { name });
  }

  async updateToken(
    id: number | string,
    input: UpdateTokenInput,
  ): Promise<UpdateTokenResult> {
    return this.requestWriteJson<UpdateTokenResult>(
      "PATCH",
      `/api/admin/tokens/${encodeURIComponent(String(id))}`,
      input,
    );
  }

  async rotateToken(id: number | string): Promise<RotateTokenResult> {
    return this.requestWriteJson<RotateTokenResult>(
      "POST",
      `/api/admin/tokens/${encodeURIComponent(String(id))}/rotate`,
      {},
    );
  }

  async getConnectionOptions(signal?: AbortSignal): Promise<ConnectionOptions> {
    return this.requestReadJson<ConnectionOptions>("/api/admin/connections/options", signal);
  }

  async renderConnectionConfig(
    input: RenderConnectionConfigInput,
    signal?: AbortSignal,
  ): Promise<RenderedClientConfig> {
    return this.requestWriteJson<RenderedClientConfig>(
      "POST",
      "/api/admin/connections/config",
      input,
      signal,
    );
  }

  async getOAuthConsent(handle: string, signal?: AbortSignal): Promise<OAuthConsent> {
    return this.requestReadJson<OAuthConsent>(`/api/admin/oauth/consent/${encodeURIComponent(handle)}`, signal);
  }

  async decideOAuthConsent(
    handle: string,
    action: "approve" | "deny",
    scopes?: string[],
  ): Promise<{ redirect_uri: string }> {
    return this.requestWriteJson("POST", `/api/admin/oauth/consent/${encodeURIComponent(handle)}`, {
      action,
      ...(scopes ? { scopes } : {}),
    });
  }

  async getProfile(source?: string, signal?: AbortSignal): Promise<{
    synthesized: { memory_id: number; text: string; updated_at: string } | null;
    facts: Array<{
      id: number;
      source: string;
      source_label: string;
      category: string;
      fact_key: string;
      statement: string;
      confirmed: boolean;
      created_at: string;
      updated_at: string;
    }>;
    sources: Array<{ source: string; source_label: string; count: number; latest_updated_at: string }>;
    people_notes: Array<{ name: string; aliases: string[]; note: string }>;
    glossary_terms: Array<{ term: string; aliases: string[]; note: string }>;
  }> {
    const q = source?.trim() ? `?source=${encodeURIComponent(source.trim())}` : "";
    return this.requestReadJson(`/api/profile${q}`, signal);
  }

  async upsertProfileFact(input: {
    category: string;
    fact_key: string;
    statement: string;
    confirmed?: boolean;
  }) {
    return this.requestWriteJson("POST", "/api/profile/facts", input);
  }

  async deleteProfileFact(id: number) {
    return this.requestWriteJson<{ ok: boolean; id: number }>("DELETE", `/api/profile/facts/${encodeURIComponent(String(id))}`);
  }

  async synthesizeProfile() {
    return this.requestWriteJson<{
      ok: boolean;
      synthesized: { memory_id: number; text: string; updated_at: string } | null;
    }>("POST", "/api/admin/profile/synthesize");
  }

  async registerOAuthClient(
    input: RegisterOAuthClientInput,
    webConsent?: boolean,
  ): Promise<RegisterOAuthClientResult> {
    return this.requestWriteJson<RegisterOAuthClientResult>(
      "POST",
      webConsent === undefined ? "/api/admin/oauth/clients" : `/api/admin/oauth/clients?web_consent=${webConsent}`,
      input,
    );
  }

  async listOAuthClients(signal?: AbortSignal): Promise<OAuthClientList> {
    return this.requestReadJson<OAuthClientList>("/api/admin/oauth/clients", signal);
  }

  async deleteOAuthClient(id: string): Promise<DeleteOAuthClientResult> {
    return this.requestWriteJson<DeleteOAuthClientResult>(
      "DELETE",
      `/api/admin/oauth/clients/${encodeURIComponent(id)}`,
    );
  }

  async getAgentAccess(signal?: AbortSignal): Promise<{ enabled: boolean }> {
    const state = await this.requestReadJson<{ enabled: boolean }>("/api/admin/agents/access", signal);
    if (typeof state.enabled !== "boolean") throw new Error("Invalid agent access state");
    return state;
  }

  async setAgentAccess(enabled: boolean): Promise<{ enabled: boolean }> {
    return this.requestWriteJson("POST", "/api/admin/agents/access", { enabled });
  }

  async getAgentPolicy(signal?: AbortSignal): Promise<AgentPolicy> {
    return this.requestReadJson<AgentPolicy>("/api/admin/agents/policy", signal);
  }

  async saveAgentPolicy(policy: AgentPolicy): Promise<AgentPolicy> {
    return this.requestWriteJson<AgentPolicy>("POST", "/api/admin/agents/policy", policy);
  }

  async getAgentActivity(signal?: AbortSignal): Promise<Record<string, unknown>> {
    return this.requestReadJson<Record<string, unknown>>("/api/admin/agents/activity", signal);
  }

  // -------------------------------------------------------------------------
  // Backups
  // -------------------------------------------------------------------------

  async listBackups(signal?: AbortSignal): Promise<BackupListResponse> {
    return this.requestReadJson<BackupListResponse>("/api/admin/backups", signal);
  }

  async createBackup(options: { include_audio?: boolean } = {}): Promise<BackupManifest> {
    return this.requestWriteJson<BackupManifest>("POST", "/api/admin/backups/create", options);
  }

  async verifyBackup(input: VerifyBackupInput): Promise<BackupVerification> {
    return this.requestWriteJson<BackupVerification>("POST", "/api/admin/backups/verify", input);
  }

  async getMemories(
    params?: MemoryQueryParams,
    signal?: AbortSignal,
  ): Promise<MemoryListResponse> {
    const qs = buildQueryString(params);
    return this.requestJson<MemoryListResponse>("GET", `/api/memories${qs}`, {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      cacheKey: `memories:${qs}`,
    });
  }

  async searchMemories(
    q: string,
    params?: MemoryQueryParams,
    signal?: AbortSignal,
  ): Promise<MemorySearchResponse> {
    const searchParams = new URLSearchParams();
    searchParams.set("q", q);
    const effectiveParams: MemoryQueryParams = {
      ...params,
      hybrid: params?.hybrid ?? true,
    };
    for (const [key, value] of Object.entries(effectiveParams)) {
      if (value === undefined || value === null || value === "") continue;
      searchParams.set(key, String(value));
    }
    const qs = `?${searchParams.toString()}`;
    return this.requestJson<MemorySearchResponse>("GET", `/api/memories/search${qs}`, {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      cacheKey: `memories_search:${qs}`,
    });
  }

  async getRecordingSegments(
    audioId: number,
    page: { offset?: number; limit?: number } = {},
    signal?: AbortSignal,
  ): Promise<RecordingSegmentsResponse> {
    if (!Number.isSafeInteger(audioId) || audioId < 1) {
      throw new ApiError(400, { code: "invalid_input" });
    }
    const query = buildQueryString({ audio_id: audioId, limit: page.limit, offset: page.offset });
    const response = await this.requestReadJson<RecordingSegmentsResponse>(`/api/segments${query}`, signal);
    // A response that ignored the recording filter cannot be used as a transcript.
    if (!Array.isArray(response.items) || response.items.some((item) => item.audio_id !== audioId)) {
      throw new ApiError(502, { code: "recording_mismatch" });
    }
    return response;
  }

  /** Explicit user choice only. Automatic capture preparation uses prepareRecording. */
  async setSpeechRecognition(enabled: boolean): Promise<PrepareFeatureResponse | PluginLifecycleActionResult> {
    return enabled ? this.prepareFeature({ feature: "recording" }) : this.disablePlugin("transcription");
  }

  async getRecordingStatus(signal?: AbortSignal): Promise<RecordingStatus> {
    return this.requestJson<RecordingStatus>("GET", "/api/recordings/status", {
      headers: { Accept: "application/json" },
      signal,
      guardTracked: true,
      silentAuth: true,
      cacheKey: "recording_status",
    });
  }

  async prepareRecording(signal?: AbortSignal): Promise<RecordingPrepareResponse> {
    return this.requestJson<RecordingPrepareResponse>(
      "POST",
      "/api/recordings/prepare",
      {
        headers: { Accept: "application/json" },
        silentAuth: true,
        guardTracked: false,
        signal,
      },
    );
  }

  async getVoiceSampleText(signal?: AbortSignal): Promise<VoiceSampleText> {
    const prompt = await this.requestReadJson<VoiceSampleText>("/api/recordings/voice-sample", signal);
    if (typeof prompt.sample_text !== "string" || !prompt.sample_text.trim()) {
      throw new ApiError(502, { code: "invalid_voice_sample_text", retry: false });
    }
    return prompt;
  }

  /** Send mono 16 kHz PCM16LE only to the instance selected when sampling began. */
  async uploadVoiceSample(
    pcm: ArrayBuffer | Uint8Array | Blob,
    instanceId: string,
    signal?: AbortSignal,
    recordingId?: string,
  ): Promise<VoiceSampleReceipt> {
    if (recordingId !== undefined && !/^[a-f0-9]{24}$/.test(recordingId)) {
      throw new ApiError(400, { code: "invalid_recording_id" });
    }
    if (!instanceId?.trim() || (this.target.instanceId && this.target.instanceId !== instanceId)) {
      throw new ApiError(409, { code: "instance_mismatch" });
    }
    const receipt = await this.requestJson<VoiceSampleReceipt>("POST", "/api/recordings/voice-sample", {
      headers: {
        Accept: "application/json",
        "Content-Type": "application/octet-stream",
        "X-MemoBaton-Instance-Id": instanceId,
        ...(recordingId ? { "recording-id": recordingId } : {}),
      },
      body: pcm,
      signal,
      // A recording must not be replayed under a refreshed identity.
      allowRefresh: false,
    });
    if (
      receipt.ok !== true ||
      (recordingId !== undefined && receipt.recording_id !== recordingId) ||
      typeof receipt.pending_id !== "string" || !receipt.pending_id.trim() ||
      typeof receipt.source !== "string" || !receipt.source.trim() ||
      !Number.isFinite(receipt.duration_ms) || receipt.duration_ms <= 0
    ) {
      throw new ApiError(502, { code: "invalid_voice_sample_receipt", retry: false });
    }
    return receipt;
  }

  async uploadRecording(
    pcm: ArrayBuffer | Uint8Array | Blob,
    headers: RecordingUploadHeaders,
    signal?: AbortSignal,
  ): Promise<RecordingUploadResult> {
    const reqHeaders: Record<string, string> = {
      "Content-Type": "application/octet-stream",
      "recording-id": headers.recordingId,
      "recorded-at-ms": String(Math.floor(headers.recordedAtMs)),
      ...(headers.extra ?? {}),
    };
    if (headers.deviceNowMs !== undefined) {
      reqHeaders["device-now-ms"] = String(Math.floor(headers.deviceNowMs));
    }
    if (headers.sourceName) {
      reqHeaders["source-name"] = headers.sourceName;
    }

    const { resp, targetSnapshot, isCurrent } = await this.execute("POST", "/api/recordings", {
      headers: reqHeaders,
      body: pcm,
      signal,
      guardTracked: false,
    });

    if (!isCurrent()) {
      throw new StaleTargetResponseError(targetSnapshot.id);
    }

    if (resp.status === 204 || resp.ok) {
      return {
        ok: true,
        status: resp.status,
        idempotent: resp.status === 204,
      };
    }

    const data = await parseJsonObject(resp);
    const err = new ApiError(resp.status, data);
    if (resp.status === 401) {
      this.onUnauthorized?.(err, targetSnapshot);
    }
    throw err;
  }

  getRecordingAudioUrl(audioId: number): string {
    const base = this.target.baseUrl.replace(/\/+$/, "");
    return `${base}/api/recordings/${encodeURIComponent(String(audioId))}/audio`;
  }

  getSegmentAudioUrl(segmentId: number): string {
    const base = this.target.baseUrl.replace(/\/+$/, "");
    return `${base}/api/segments/${encodeURIComponent(String(segmentId))}/audio`;
  }

  private windows = new WeakMap<AudioWindow, { session: AbortSignal; audioId: number; principal: string }>();

  get sessionSignal() {
    return this.sessionController.signal;
  }

  async recordingWindow(audioId: number, signal: AbortSignal, cue: number, previous?: AudioWindow, until?: number) {
    const session = this.sessionSignal;
    const revision = this.accessRevision;
    const principal = this.getCurrentPrincipalKey();
    const check = () => {
      if (this.held || revision !== this.accessRevision || session.aborted || signal.aborted || principal !== this.getCurrentPrincipalKey())
        throw new StaleTargetResponseError(this.target.id);
    };
    const owner = previous && this.windows.get(previous);
    const reusable = owner?.session === session && owner.audioId === audioId && owner.principal === principal;
    const result = await readWindow(async (range) => {
      check();
      return this.fetchRecordingAudio(audioId, { signal, range });
    }, cue, reusable ? previous : undefined, until);
    check();
    this.windows.set(result, { session, audioId, principal });
    return result;
  }

  /** Fetch stitched cross-clip audio window for a single utterance segment via Range requests. */
  async segmentAudioWindow(
    segmentId: number,
    signal: AbortSignal,
    cue = 0,
    previous?: AudioWindow,
  ): Promise<AudioWindow> {
    const session = this.sessionSignal;
    const revision = this.accessRevision;
    const principal = this.getCurrentPrincipalKey();
    const check = () => {
      if (this.held || revision !== this.accessRevision || session.aborted || signal.aborted || principal !== this.getCurrentPrincipalKey())
        throw new StaleTargetResponseError(this.target.id);
    };
    const owner = previous && this.windows.get(previous);
    const segmentKey = -Math.abs(segmentId) - 1;
    const reusable = owner?.session === session && owner.audioId === segmentKey && owner.principal === principal;
    const result = await readWindow(async (range) => {
      check();
      return this.fetchAudioPath(
        `/api/segments/${encodeURIComponent(String(segmentId))}/audio`,
        { signal, range },
      );
    }, cue, reusable ? previous : undefined);
    check();
    this.windows.set(result, { session, audioId: segmentKey, principal });
    return result;
  }

  /** Compatibility for short recordings only. Long recordings require recordingWindow. */
  async recordingBlob(audioId: number, signal: AbortSignal, chunkSize = audioLimit): Promise<Blob> {
    if (!Number.isSafeInteger(chunkSize) || chunkSize <= 0)
      throw new ApiError(400, { code: "invalid_input" });
    const session = this.sessionSignal;
    const length = Math.min(chunkSize, audioLimit);
    const bytes = new Uint8Array(audioLimit);
    let offset = 0;
    let total: number | undefined;
    for (;;) {
      const range = `bytes=${offset}-${offset + length - 1}`;
      const part = await this.fetchRecordingAudio(audioId, { signal, range });
      if (session.aborted || signal.aborted) throw new StaleTargetResponseError(this.target.id);
      if (part.status === 200 && !offset) return new Blob([part.data], { type: part.contentType });
      const count = rangeTotal(part, offset, length);
      if (count > audioLimit || (total != null && total !== count))
        throw new ApiError(502, { code: "recording_mismatch" });
      total = count;
      bytes.set(new Uint8Array(part.data), offset);
      offset += part.data.byteLength;
      if (offset === total) return new Blob([bytes.slice(0, total)], { type: part.contentType });
    }
  }

  async fetchRecordingAudio(
    audioId: number,
    options?: { range?: string; signal?: AbortSignal },
  ): Promise<RecordingAudioResult> {
    return this.fetchAudioPath(
      `/api/recordings/${encodeURIComponent(String(audioId))}/audio`,
      options,
    );
  }

  private async fetchAudioPath(
    path: string,
    options?: { range?: string; signal?: AbortSignal },
  ): Promise<RecordingAudioResult> {
    const headers: Record<string, string> = {
      Accept: "audio/wav, application/json",
    };
    headers.Range = options?.range ?? `bytes=0-${audioLimit - 1}`;
    const { resp, targetSnapshot, isCurrent } = await this.execute(
      "GET",
      path,
      {
        headers,
        signal: options?.signal,
        guardTracked: false,
      },
    );

    if (!isCurrent()) {
      throw new StaleTargetResponseError(targetSnapshot.id);
    }

    const signals = options?.signal ? [this.sessionSignal, options.signal] : [this.sessionSignal];
    if (resp.status === 200 || resp.status === 206) {
      const data = await boundedAudio(resp, signals);
      if (!isCurrent() || options?.signal?.aborted) {
        throw new StaleTargetResponseError(targetSnapshot.id);
      }
      return {
        status: resp.status,
        contentType: resp.headers.get("content-type") || "audio/wav",
        contentRange: resp.headers.get("content-range"),
        acceptRanges: resp.headers.get("accept-ranges"),
        data,
      };
    }

    // Do not trust error pages to be small or to contain a public message.
    let errData: Record<string, unknown> | null = null;
    if (!resp.body) errData = await parseJsonObject(resp);
    else {
      try {
        const body = JSON.parse(new TextDecoder().decode(await boundedAudio(resp, signals)));
        if (typeof body?.code === "string") errData = { code: body.code };
      } catch { /* Preserve the HTTP status even for malformed error bodies. */ }
    }
    if (!isCurrent() || options?.signal?.aborted) throw new StaleTargetResponseError(targetSnapshot.id);
    const err = new ApiError(resp.status, enrichErrorBody(errData, resp.headers));
    if (resp.status === 401) {
      this.onUnauthorized?.(err, targetSnapshot);
    }
    throw err;
  }

  async deleteRecording(audioId: number): Promise<DeleteRecordingResult> {
    return this.requestWriteJson<DeleteRecordingResult>(
      "DELETE",
      `/api/recordings/${encodeURIComponent(String(audioId))}`,
    );
  }

  // -------------------------------------------------------------------------
  // Guided Use: Catalog, Prepare Jobs, Voiceprint Enroll, Retranscribe,
  // Segment Edit, Guided Settings, Watchlist, Network & Tailscale Funnel
  // -------------------------------------------------------------------------

  async getResourceCatalog(
    lang: "zh" | "en" = "zh",
    signal?: AbortSignal,
  ): Promise<ResourceCatalogResponse> {
    const qs = buildQueryString({ lang });
    return this.requestReadJson<ResourceCatalogResponse>(
      `/api/admin/resources/catalog${qs}`,
      signal,
    );
  }

  async prepareFeature(
    input: PrepareFeatureInput,
    signal?: AbortSignal,
  ): Promise<PrepareFeatureResponse> {
    return this.requestWriteJson<PrepareFeatureResponse>(
      "POST",
      "/api/admin/features/prepare",
      input,
      signal,
    );
  }

  async getResourceJobs(signal?: AbortSignal): Promise<ResourceJobsResponse> {
    return this.requestReadJson<ResourceJobsResponse>(
      "/api/admin/resources/jobs",
      signal,
    );
  }

  async matchVoiceHistory(cursor: { revision: number; until: number } | null, signal: AbortSignal) {
    const batch = await this.requestJson<{ matched: number; next: { revision: number; until: number } | null }>(
      "POST", "/api/admin/voiceprint/history", {
        headers: { "X-MemoBaton-Admin": "1", "Content-Type": "application/json" },
        body: JSON.stringify({ confirm: true, cursor }), allowRefresh: false, signal,
      },
    );
    const next = batch.next;
    if (!Number.isSafeInteger(batch.matched) || batch.matched < 0 ||
        (next !== null && (!next || !Number.isSafeInteger(next.until) || next.until <= 0 ||
          !Number.isSafeInteger(next.revision) || (cursor && (next.revision !== cursor.revision || next.until >= cursor.until)))))
      throw new ApiError(502, { code: "invalid_history_response" });
    return batch;
  }

  async enrollVoiceprint(
    input: EnrollVoiceprintInput,
  ): Promise<EnrollVoiceprintResult> {
    if (input.create_only) {
      return this.requestJson<EnrollVoiceprintResult>("POST", "/api/admin/voiceprint/enroll", {
        headers: { "X-MemoBaton-Admin": "1", "Content-Type": "application/json" },
        body: JSON.stringify(input), allowRefresh: false,
      });
    }
    return this.requestWriteJson<EnrollVoiceprintResult>(
      "POST",
      "/api/admin/voiceprint/enroll",
      input,
    );
  }

  async retranscribeRecording(
    recordingId: number,
    input: RetranscribeRecordingInput = {},
  ): Promise<RetranscribeRecordingResult> {
    return this.requestWriteJson<RetranscribeRecordingResult>(
      "POST",
      `/api/recordings/${encodeURIComponent(String(recordingId))}/retranscribe`,
      input,
    );
  }

  async editSegment(
    segmentId: number,
    input: EditSegmentInput,
  ): Promise<EditSegmentResult> {
    return this.requestWriteJson<EditSegmentResult>(
      "PATCH",
      `/api/segments/${encodeURIComponent(String(segmentId))}`,
      input,
    );
  }

  async getTodoSources(signal?: AbortSignal) {
    return this.requestReadJson<{ agent: boolean; voice: boolean }>("/api/admin/todo-sources", signal);
  }

  async updateTodoSource(source: "agent" | "voice", enabled: boolean) {
    return this.requestJson<{ agent: boolean; voice: boolean }>("PUT", "/api/admin/todo-sources", {
      headers: { "X-MemoBaton-Admin": "1", "Content-Type": "application/json" },
      body: JSON.stringify({ source, enabled }), allowRefresh: false,
    });
  }

  async getGuidedSettings(signal?: AbortSignal): Promise<GuidedSettings> {
    return this.requestReadJson<GuidedSettings>(
      "/api/admin/guided-settings",
      signal,
    );
  }

  async updateGuidedSettings(
    settings: GuidedSettings,
    options?: { includeVoiceDelay?: boolean },
  ): Promise<GuidedSettings> {
    const { voice_silence_secs, ...rest } = settings;
    const payload = options?.includeVoiceDelay
      ? { ...rest, voice_silence_secs }
      : rest;
    return this.requestWriteJson<GuidedSettings>(
      "PUT",
      "/api/admin/guided-settings",
      payload,
    );
  }

  async getWatchlist(
    limit = 20,
    signal?: AbortSignal,
  ): Promise<WatchlistResponse> {
    const qs = buildQueryString({ limit });
    return this.requestReadJson<WatchlistResponse>(
      `/api/admin/watchlist${qs}`,
      signal,
    );
  }

  async dismissWatchlistItem(id: string): Promise<DismissWatchlistResult> {
    return this.requestWriteJson<DismissWatchlistResult>(
      "POST",
      `/api/admin/watchlist/${encodeURIComponent(id)}/dismiss`,
      {},
    );
  }

  async getNetworkStatus(signal?: AbortSignal): Promise<NetworkStatusResponse> {
    return this.requestReadJson<NetworkStatusResponse>(
      "/api/admin/network/status",
      signal,
    );
  }

  async saveAdvertisedUrls(urls: string[]): Promise<SaveAdvertisedUrlsResult> {
    return this.requestWriteJson<SaveAdvertisedUrlsResult>(
      "POST",
      "/api/admin/network/advertised",
      { urls },
    );
  }

  async configureFunnel(input: FunnelConfigInput): Promise<FunnelConfigResult> {
    return this.requestWriteJson<FunnelConfigResult>(
      "POST",
      "/api/admin/network/funnel",
      input,
    );
  }

  async listPeople(signal?: AbortSignal): Promise<{ items: PersonNote[] }> {
    const data = await this.requestReadJson<{ items?: PersonNote[] } | PersonNote[]>(
      "/api/admin/people",
      signal,
    );
    return Array.isArray(data) ? { items: data } : { items: data?.items ?? [] };
  }

  async upsertPerson(input: PersonNote): Promise<PersonNote> {
    return this.requestWriteJson<PersonNote>("PUT", "/api/admin/people", input);
  }

  async deletePerson(id: number): Promise<{ ok?: boolean; deleted?: boolean }> {
    return this.requestWriteJson<{ ok?: boolean; deleted?: boolean }>(
      "DELETE",
      `/api/admin/people/${encodeURIComponent(String(id))}`,
    );
  }

  async listGlossary(signal?: AbortSignal): Promise<{ items: GlossaryTerm[] }> {
    const data = await this.requestReadJson<{ items?: GlossaryTerm[] } | GlossaryTerm[]>(
      "/api/admin/glossary",
      signal,
    );
    return Array.isArray(data) ? { items: data } : { items: data?.items ?? [] };
  }

  async upsertGlossary(input: GlossaryTerm): Promise<GlossaryTerm> {
    return this.requestWriteJson<GlossaryTerm>("PUT", "/api/admin/glossary", input);
  }

  async deleteGlossary(id: number): Promise<{ ok?: boolean; deleted?: boolean }> {
    return this.requestWriteJson<{ ok?: boolean; deleted?: boolean }>(
      "DELETE",
      `/api/admin/glossary/${encodeURIComponent(String(id))}`,
    );
  }

  async getRecentFocus(signal?: AbortSignal): Promise<RecentFocusResponse> {
    const data = await this.requestReadJson<RecentFocusResponse>(
      "/api/memories/recent-focus",
      signal,
    );
    return {
      updated_at: data?.updated_at ?? null,
      items: Array.isArray(data?.items) ? (data.items as RecentFocusItem[]) : [],
    };
  }

  async getCommitmentReviews(signal?: AbortSignal): Promise<CommitmentReviewsResponse> {
    const data = await this.requestReadJson<CommitmentReviewsResponse>(
      "/api/commitments/reviews",
      signal,
    );
    return {
      items: Array.isArray(data?.items) ? (data.items as CommitmentReview[]) : [],
    };
  }

  async triggerOrganizeReview(): Promise<OrganizeReviewResult> {
    return this.requestWriteJson<OrganizeReviewResult>(
      "POST",
      "/api/admin/organize/review",
      {},
    );
  }

  async getUpdateStatus(signal?: AbortSignal): Promise<UpdateStatusResponse> {
    return this.requestReadJson<UpdateStatusResponse>("/api/admin/updates/status", signal);
  }

  async checkUpdates(): Promise<UpdateStatusResponse> {
    return this.requestWriteJson<UpdateStatusResponse>("POST", "/api/admin/updates/check", {});
  }

  async installUpdate(target: "web" | "mobile" | "desktop"): Promise<UpdateInstallResponse> {
    return this.requestWriteJson<UpdateInstallResponse>("POST", "/api/admin/updates/install", { target });
  }

  async getCentersStatus(signal?: AbortSignal): Promise<CenterGroupStatus> {
    return this.requestReadJson<CenterGroupStatus>("/api/admin/centers", signal);
  }

  async createCenterInvite(input: { base_url?: string; display_name?: string; ttl_secs?: number }): Promise<CenterInviteCreateResult> {
    return this.requestWriteJson<CenterInviteCreateResult>("POST", "/api/admin/centers/invites", input);
  }

  async cancelCenterInvite(id: string): Promise<{ ok: boolean; cancelled: boolean }> {
    return this.requestWriteJson<{ ok: boolean; cancelled: boolean }>(
      "DELETE",
      `/api/admin/centers/invites/${encodeURIComponent(id)}`,
    );
  }

  async previewCenterInvite(url: string): Promise<CenterInvitePreview> {
    return this.requestWriteJson<CenterInvitePreview>("POST", "/api/admin/centers/join/preview", { url });
  }

  async joinCenterGroup(input: { url: string; display_name?: string }): Promise<{ ok: boolean; member: CenterMemberRecord }> {
    return this.requestWriteJson<{ ok: boolean; member: CenterMemberRecord }>("POST", "/api/admin/centers/join", input);
  }

  async completeDesktopSetup(
    input: { mode: "standalone" } | { mode: "remote_only"; url: string },
  ): Promise<{ ok: boolean; mode: string; remote_url?: string; launch_url?: string; hub_name?: string; instance_id?: string }> {
    return this.requestWriteJson("POST", "/api/admin/desktop/setup", input);
  }

  async listGroupAgents(signal?: AbortSignal): Promise<GroupAgentsResponse> {
    return this.requestReadJson<GroupAgentsResponse>("/api/admin/centers/agents", signal);
  }

  async updateGroupAgent(
    agentId: string,
    patch: {
      display_name?: string;
      description?: string;
      scopes?: string[];
      allowed_sources?: string[] | null;
      sync_policy?: TokenSyncPolicy | null;
      status?: "active" | "paused" | "revoked";
    },
  ): Promise<{ ok: boolean; agent: GroupAgentRecord }> {
    return this.requestWriteJson<{ ok: boolean; agent: GroupAgentRecord }>(
      "PATCH",
      `/api/admin/centers/agents/${encodeURIComponent(agentId)}`,
      patch,
    );
  }

  async revokeGroupAgent(agentId: string): Promise<{ ok: boolean }> {
    return this.requestWriteJson<{ ok: boolean }>(
      "DELETE",
      `/api/admin/centers/agents/${encodeURIComponent(agentId)}`,
    );
  }

  async revokeGroupAgentAttachment(agentId: string, attachmentId: string): Promise<{ ok: boolean }> {
    return this.requestWriteJson<{ ok: boolean }>(
      "DELETE",
      `/api/admin/centers/agents/${encodeURIComponent(agentId)}/attachments/${encodeURIComponent(attachmentId)}`,
    );
  }

  async syncCenterNow(): Promise<{ ok: boolean; results: Array<Record<string, unknown>> }> {
    return this.requestWriteJson<{ ok: boolean; results: Array<Record<string, unknown>> }>("POST", "/api/admin/centers/sync", {});
  }

  async updateCenterMemberAddresses(memberId: string, addresses: string[]): Promise<{ ok: boolean; member: CenterMemberRecord }> {
    return this.requestWriteJson<{ ok: boolean; member: CenterMemberRecord }>(
      "POST",
      `/api/admin/centers/members/${encodeURIComponent(memberId)}/addresses`,
      { addresses },
    );
  }

  async removeCenterMember(memberId: string): Promise<{ ok: boolean; removed: boolean }> {
    return this.requestWriteJson<{ ok: boolean; removed: boolean }>(
      "DELETE",
      `/api/admin/centers/members/${encodeURIComponent(memberId)}`,
    );
  }

  async setDesktopLanAccess(enabled: boolean): Promise<{ ok: boolean; local_server_lan_enabled?: boolean }> {
    return this.requestWriteJson<{ ok: boolean; local_server_lan_enabled?: boolean }>(
      "POST",
      "/api/admin/network/lan-access",
      { enabled },
    );
  }

  async updateCenterSyncSettings(input: { share_llm_credentials?: boolean; llm_explicitly_disabled?: boolean }): Promise<Record<string, unknown>> {
    return this.requestWriteJson<Record<string, unknown>>("PUT", "/api/admin/centers/sync-settings", input);
  }

  async restoreCenterConfigBackup(key?: string): Promise<{ ok: boolean; restored: string[] }> {
    return this.requestWriteJson<{ ok: boolean; restored: string[] }>("POST", "/api/admin/centers/config/restore", key ? { key } : {});
  }

  async getAsrDelegate(signal?: AbortSignal): Promise<{ ok: boolean; asr_delegate: { target_member_id?: string | null; fallback_local: boolean; asr_disabled: boolean } }> {
    return this.requestJson("GET", "/api/admin/centers/asr-delegate", { signal });
  }

  async updateAsrDelegate(input: { target_member_id?: string | null; fallback_local: boolean; asr_disabled: boolean }): Promise<Record<string, unknown>> {
    return this.requestWriteJson<Record<string, unknown>>("PUT", "/api/admin/centers/asr-delegate", input);
  }

  async updateCaptureControlPolicy(allow_remote_control: boolean): Promise<{ ok: boolean; allow_remote_control: boolean }> {
    return this.requestWriteJson<{ ok: boolean; allow_remote_control: boolean }>(
      "PUT",
      "/api/admin/centers/capture-control-policy",
      { allow_remote_control },
    );
  }

  async sendRemoteCaptureControl(memberId: string, action: "start" | "pause" | "stop"): Promise<{ ok: boolean; status: string }> {
    return this.requestWriteJson<{ ok: boolean; status: string }>(
      "POST",
      `/api/admin/centers/members/${encodeURIComponent(memberId)}/capture-control`,
      { action },
    );
  }

  async copyCenterMedia(target_member_id: string, audio_ids: number[]): Promise<{ ok: boolean; results: Array<Record<string, unknown>> }> {
    return this.requestWriteJson<{ ok: boolean; results: Array<Record<string, unknown>> }>(
      "POST",
      "/api/admin/centers/media/copy",
      { target_member_id, audio_ids },
    );
  }
}

export function parseCenterInviteLink(raw: string): ParsedCenterInvite | null {
  const trimmed = String(raw || "").trim();
  const hashIdx = trimmed.indexOf("#");
  if (hashIdx <= 0) return null;
  const baseUrl = trimmed.slice(0, hashIdx).trim().replace(/\/+$/, "");
  const frag = trimmed.slice(hashIdx + 1);
  if (!frag.startsWith("center-invite=")) return null;
  if (!backendAddressKind(baseUrl)) return null;
  const parts = frag.slice("center-invite=".length).split(".");
  if (parts.length !== 3) return null;
  const [inviteId, secret, pubHex] = parts.map((s) => s.trim());
  if (!inviteId || !/^[a-zA-Z0-9-]{1,64}$/.test(inviteId)) return null;
  if (!secret || !/^[A-Za-z0-9_-]{43}$/.test(secret)) return null;
  if (!pubHex || !/^[0-9a-fA-F]{64}$/.test(pubHex)) return null;
  return { baseUrl, inviteId, secret, issuerPubKey: pubHex.toLowerCase() };
}

/** @deprecated Use MemoBatonClient. */
export const MemophinClient = MemoBatonClient;
export type MemophinClient = MemoBatonClient;
