import { Snapshots } from "./snapshots.ts";
import { ui } from "../../shared/src/ui.ts";
import {
  accessKey,
  ApiError,
  backendAddressKind,
  canCorrectSpeech,
  canPlaySpeech,
  FetchRequestAdapter,
  MemoBatonClient,
  MemoryCredentialStore,
  type BackendTarget,
} from "@memobaton/shared";
import { advertised, type Model } from "./domain";
// Display metadata only. Never use a saved name to identify a target or a grant.
export function savedHubName(instance?: string | null) {
  try {
    return instance && localStorage.getItem("memobaton.hub.name." + instance);
  } catch {
    return null;
  }
}

let viewSequence = 0;
export class Session {
  // A second grant can share the same source and instance. Never reuse its React tree.
  readonly viewId = ++viewSequence;
  // Shared views use compact copy only in the mobile app.
  readonly mobile: boolean = false;
  remoteSnapshots?: Snapshots;
  protected startSnapshots(identity: Parameters<typeof accessKey>[0] & { allowed_tools: string[] }) {
    this.grant = accessKey(identity);
    this.tools = JSON.stringify([...(identity.allowed_tools ?? [])].sort());
    if (this.target.mode !== "remote" || backendAddressKind(this.target.baseUrl) === "loopback") return;
    for (const tool of identity.allowed_tools ?? []) this.allowedTools.add(tool);
    const store = this.remoteSnapshots = new Snapshots();
    this.client.onDataWrite = () => store.invalidate();
    if (typeof document !== "undefined" && document.hidden) store.pause();
  }
  readonly credentials = new MemoryCredentialStore();
  readonly client: MemoBatonClient;
  readonly target: BackendTarget;
  cloudSpeech?: { baseUrl: string; model: string; apiKey: string };
  readonly approvals = new Set<string>();
  readonly drafts: Map<string, Model> = new Map();
  readonly draftSecrets: Map<string, { provider: string; url: string; secret: string }> = new Map();
  readonly probes = new Map<string, string>();
  preferenceKey = "";
  private desktopScopes: string[] = [];
  private grant = "";
  private tools = "";
  transcriptOnly = false;
  canViewTimeline = false;
  expired?: () => void;
  get scopes() {
    const session = this as Session & { identity?: { scopes: string[] } };
    return session.identity?.scopes ?? this.desktopScopes;
  }
  // Only remote snapshot sessions have a tool set bound to this view.
  get canReadTodos() {
    return !this.remoteSnapshots || this.allowedTools.has("list_todos");
  }
  get hasAgenda() {
    return this.canReadTodos || this.allowedTools.has("create_todo");
  }
  get canReadChats() {
    return !this.remoteSnapshots || (this.allowedTools.has("list_agent_conversations") && this.allowedTools.has("list_project_history"));
  }
  get canReadSegments() {
    return !this.remoteSnapshots || this.allowedTools.has("get_transcripts");
  }
  get canReadActivity() {
    return !this.remoteSnapshots || this.allowedTools.has("search_memories") || this.allowedTools.has("get_transcripts");
  }
  get canPlaySpeech() {
    return canPlaySpeech(this.scopes);
  }
  get canCorrectSpeech() {
    return canCorrectSpeech(this.scopes);
  }
  get canListTokens() {
    return this.scopes.includes("owner");
  }
  addresses: string[] = [];
  publishedAddresses: string[] = [];
  tailscale?: { privateAddress?: string; funnelAddress?: string };
  constructor(
    private readonly fallbackLabel: string,
    baseUrl: string,
  ) {
    this.target = {
      id: baseUrl,
      credentialRef: baseUrl,
      mode: "remote",
      runtime: "rust",
      baseUrl,
      label: fallbackLabel,
      status: "connecting",
    };
    this.client = new MemoBatonClient({
      target: this.target,
      requestAdapter: new FetchRequestAdapter({
        fetchImpl: (input, init) => fetch(input, { ...init, cache: "no-store" }),
      }),
      credentialStore: this.credentials,
      onUnauthorized: () => this.expired?.(),
    });
  }
  hubName = "";
  onNameChange?: () => void;
  get label() {
    return this.hubName || this.fallbackLabel;
  }
  setHubName(name?: string | null) {
    const next = name || "";
    if (this.hubName === next) return;
    this.hubName = next;
    try {
      if (this.target.instanceId && next)
        localStorage.setItem("memobaton.hub.name." + this.target.instanceId, next);
    } catch {
      // Storage is optional. The authenticated hub remains authoritative.
    }
    this.onNameChange?.();
  }
  async connect(token: string, expectedInstance?: string | null) {
    const { instance_id } = await this.client.getInstance();
    if (!instance_id) throw Error(ui("无法验证后端实例", "Cannot verify server"));
    if (expectedInstance && instance_id !== expectedInstance)
      throw new ApiError(409, { code: "instance_mismatch" });
    this.target.instanceId = instance_id;
    this.target.id = this.target.credentialRef = JSON.stringify([this.target.baseUrl, instance_id]);
    this.credentials.set(this.target.id, token);
    this.client.switchTarget(this.target);
    const core = await this.network();
    const readAt = performance.now();
    const identity = await this.client.context<{ hub_name?: string | null; source: string; scopes: string[]; allowed_tools: string[] }>(
      "get_my_permissions",
      {},
    );
    if (!identity.source) throw Error(ui("无法验证身份", "Cannot verify identity"));
    this.setHubName(identity.hub_name);
    this.desktopScopes = identity.scopes || [];
    this.client.bindAccess(identity);
    this.startSnapshots(identity);
    this.remoteSnapshots?.seed("core", core, readAt);
    const tools = new Set(identity.allowed_tools);
    this.canViewTimeline = tools.has("list_agent_conversations") && tools.has("list_project_history") && tools.has("get_transcripts");
    this.transcriptOnly =
      !this.canPlaySpeech &&
      tools.has("get_transcripts") &&
      !tools.has("list_agent_conversations") &&
      !tools.has("list_todos");
    this.preferenceKey = JSON.stringify([instance_id, identity.source]);
  }
  protected matchesGrant(identity: Parameters<typeof accessKey>[0] & { allowed_tools?: string[] }) {
    return this.grant === accessKey(identity) &&
      (!this.remoteSnapshots || this.tools === JSON.stringify([...(identity.allowed_tools ?? [])].sort()));
  }
  async verifyAccess(signal: AbortSignal) {
    const before = this.hubName;
    const identity = await this.client.context<{ hub_name?: string | null; source: string; scopes: string[]; allowed_tools?: string[] }>(
      "get_my_permissions",
      {},
      signal,
    );
    if (!this.matchesGrant(identity)) return false;
    if (!signal.aborted && before === this.hubName) this.setHubName(identity.hub_name);
    return true;
  }
  async network(signal?: AbortSignal) {
    const core = await this.client.getCoreStatus(signal);
    signal?.throwIfAborted();
    if (core.instance_id !== this.target.instanceId) throw Error(ui("实例已变化", "Hub changed"));
    const current = this.target.baseUrl;
    const lan = backendAddressKind(current) === "lan-http" ? [current] : [];
    this.publishedAddresses = advertised(core.advertised_urls || []);
    this.addresses = advertised([...(core.advertised_urls || []), ...lan]);
    for (const k of this.probes.keys()) if (!this.addresses.includes(k)) this.probes.delete(k);
    return core;
  }
  readonly tabState = new Map<string, unknown>();
  readonly allowedTools = new Set<string>();
  // Pause remote snapshot reads during visibility changes or access holds.
  // Avoid hiding document.body or detaching #root so transient 403s do not
  // blank the entire screen or tear down open dialogs.
  protectView() {
    const store = this.remoteSnapshots;
    const pause = () => store?.pause();
    const refresh = (event: Event) => {
      if (document.hidden) pause();
      else store?.resume(event.type === "online" || event.type === "pageshow");
    };
    if (store) {
      document.addEventListener("visibilitychange", refresh);
      window.addEventListener("pagehide", pause);
      window.addEventListener("pageshow", refresh);
      window.addEventListener("online", refresh);
      if (document.hidden) pause();
      else store.resume();
    }
    const unsubscribe = this.client.onAccessHold((value) => {
      this.remoteSnapshots?.hold(value);
    });
    return () => {
      window.removeEventListener("pageshow", refresh);
      window.removeEventListener("online", refresh);
      window.removeEventListener("pagehide", pause);
      document.removeEventListener("visibilitychange", refresh);
      unsubscribe();
    };
  }
  close() {
    this.tabState.clear();
    this.remoteSnapshots?.close();
    this.expired = undefined;
    this.client.invalidateSession();
    this.client.invalidateTargetCache(this.target.id);
    this.credentials.clear(this.target.id);
    this.cloudSpeech = undefined;
    this.approvals.clear();
    this.drafts.clear();
    this.draftSecrets.clear();
    this.probes.clear();
  }
}
