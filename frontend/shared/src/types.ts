export type BackendTargetMode = "local" | "remote";
export type BackendTargetRuntime = "rust" | "remote";

export type BackendTargetStatus =
  | "idle"
  | "connecting"
  | "online"
  | "offline"
  | "unauthorized";

export interface BackendTarget {
  id: string;
  mode: BackendTargetMode;
  runtime?: BackendTargetRuntime;
  baseUrl: string;
  label: string;
  credentialRef: string;
  instanceId?: string | null;
  capabilitiesVersion?: string | null;
  status: BackendTargetStatus;
}

export interface HostCapabilityProvider {
  available: boolean;
  source?: string;
  [key: string]: unknown;
}

export interface HostCapabilities {
  kind: string;
  platform: string;
  architecture: string;
  runtime: string;
  runtime_version: string;
  features: Record<string, boolean>;
  providers: Record<string, HostCapabilityProvider>;
  executables?: Record<string, boolean>;
  loopback_url?: string;
  advertised_urls?: string[];
  external_access?: boolean;
  low_power?: boolean;
}

export type PluginUninstallScope = "assets_and_state" | "state_only" | "none" | string;
export type PluginUpdateScope = "assets" | "packages" | "host_package" | "none" | string;

export interface PluginLifecycle {
  can_enable: boolean;
  can_disable: boolean;
  can_uninstall: boolean;
  can_update: boolean;
  uninstall_scope: PluginUninstallScope;
  update_scope: PluginUpdateScope;
  asset_bytes: number;
  version: string;
  last_error?: string;
  stop_failed?: boolean;
}

export interface PluginProviderOption {
  id?: string;
  provider?: string;
  label?: string;
  capability?: string;
  requires?: string[];
  [key: string]: unknown;
}

export interface PluginManifest {
  id: string;
  version: string;
  core_version?: string;
  platforms: string[];
  architectures: string[];
  entrypoint?: string;
  dependencies?: string[];
  permissions?: string[];
  provides?: string[];
  config_schema?: Array<Record<string, unknown>>;
  provider_options?: PluginProviderOption[];
  operations?: string[];
  group?: string;
  requires?: string[];
  builtin?: boolean;
}

export interface PluginProviderRuntimeInfo {
  id: string;
  available: boolean;
  managed_by?: string;
  source?: string;
  model?: string;
  label?: string;
  ready?: boolean;
}

export type PluginEffectiveState =
  | "disabled"
  | "low_power_paused"
  | "running"
  | "error"
  | "restart_required"
  | "standby"
  | "missing_runtime"
  | "unconfigured";

export interface PluginInfo {
  id?: string;
  selected: boolean;
  enabled?: boolean;
  installed: boolean;
  loaded?: boolean;
  worker?: boolean;
  running_workers?: number;
  low_power_paused?: boolean;
  restart_required?: boolean;
  extra?: string;
  effective_state?: PluginEffectiveState | string;
  state?:
    | "off"
    | "missing_runtime"
    | "unconfigured"
    | "standby"
    | "running"
    | "degraded"
    | "error"
    | "low_power_paused"
    | "restart_required"
    | string;
  reason?: "off" | "explicit" | "auto" | "scene" | "dependency" | string;
  model_state?: "ready" | "downloading" | "failed" | "local_missing" | "missing" | string;
  last_error?: string;
  recovery?: string;
  configured?: boolean;
  compatible?: boolean;
  stop_failed?: boolean;
  phase?: string;
  https_ready?: boolean;
  cert_error?: string;
  install_state?: string;
  contract_version?: string;
  manifest?: PluginManifest;
  providers?: PluginProviderRuntimeInfo[];
  lifecycle?: PluginLifecycle;
}

export interface PluginsStatusResponseShape {
  host: HostCapabilities;
  components: Record<string, PluginInfo>;
  selected: string[];
  enabled: string[];
  disabled: string[];
  low_power?: boolean;
}

export interface PluginLifecycleActionResult {
  ok: boolean;
  plugin_id: string;
  action: "enable" | "disable" | "uninstall" | "update" | string;
  restart_required?: boolean;
  stop_failed?: boolean;
  error?: string;
  plugin?: PluginInfo;
  plugins?: PluginsStatusResponseShape;
}

export interface PluginUninstallResult extends PluginLifecycleActionResult {
  action: "uninstall" | string;
  dry_run: boolean;
  uninstall_scope: PluginUninstallScope;
  paths?: string[];
  removed_paths?: string[];
  reclaimable_bytes: number;
  removed_bytes?: number;
  preserves: string[];
}

export interface PluginUpdateResult extends PluginLifecycleActionResult {
  action: "update" | string;
  check_only: boolean;
  update_scope: PluginUpdateScope;
  updated: boolean;
  available: boolean;
  current_version?: string | null;
  latest_version?: string | null;
  message?: string;
}

export interface PluginUpdateOptions {
  checkOnly?: boolean;
  check_only?: boolean;
  channel?: string;
  version?: string;
  [key: string]: unknown;
}

export type MemoryKind =
  | "conversation"
  | "summary"
  | "observation"
  | "profile"
  | "segment"
  | "activity";

export interface MemoryItem {
  covers_from?: string;
  covers_to?: string;
  created_at?: string;
  id: string;
  kind: MemoryKind | string;
  text: string;
  original_text?: string;
  body?: string;
  display_title?: string;
  display_summary?: string;
  source: string;
  source_kind: string;
  sources?: Array<{ name: string; kind: string }>;
  time: string;
  ended?: string;
  edited?: string;
  language?: string;
  confidence?: number;
  speaker?: "me" | "other" | string;
  title?: string;
  details?: Record<string, unknown>;
  tags?: {
    topic?: string[];
    person?: string[];
    keyword?: string[];
  };
  edited_by?: string;
  speaker_label?: string;
  speaker_confirmed?: boolean;
  text_corrected?: boolean;
  revised_text?: string | null;
  skipped?: boolean;
  spanned_audio_ids?: number[];
  needs_refresh?: boolean;
  heard_by?: string[];
  has_audio?: boolean;
  audio_id?: number;
}

export interface MemoryQueryParams {
  device?: string;
  audio_id?: number;
  limit?: number;
  offset?: number;
  cursor?: string;
  source?: string;
  kind?: string;
  since?: string;
  until?: string;
  date?: string;
  hybrid?: boolean;
}

export interface MemoryListResponse {
  devices?: string[] | null;
  items?: MemoryItem[];
  memories?: MemoryItem[];
  has_more?: boolean;
  offset?: number;
  next_offset?: number | null;
  next_cursor?: string | null;
  total?: number;
}

export interface MemorySearchResponse {
  query?: string;
  items?: MemoryItem[];
  memories?: MemoryItem[];
  results?: MemoryItem[];
  has_more?: boolean;
  offset?: number;
  next_offset?: number | null;
  total?: number;
  search_mode?: "hybrid" | "fts5" | "like" | string;
}

export interface MemoryDetailResponse {
  memory: MemoryItem | Record<string, unknown>;
  segments: Array<Record<string, unknown>>;
}

export interface VoiceReviewState {
  version: number;
  text: string;
}

export interface UpdateMemoryInput {
  reviewed_transcript?: boolean;
  version: number;
  reason: string;
  text?: string;
  title?: string;
  my_todos?: unknown[];
  their_commitments?: unknown[];
  decisions?: unknown[];
  next_steps?: unknown[];
}

export interface DeleteMemoryResult {
  ok: boolean;
  deleted: boolean;
  id: string | number;
}

export interface RestoreMemoryResult {
  ok: boolean;
  restored: boolean;
  id: string | number;
}

export interface RevertMemoryInput {
  edit_id: string | number;
  version: number;
  confirm: true;
}

export interface RecordingSegment {
  original_text?: string;
  revised_text?: string | null;
  skipped?: boolean;
  spanned_audio_ids?: number[];
  id: number;
  audio_id: number;
  source: string;
  source_kind: string;
  started_at: string;
  ended_at: string;
  text: string;
  language?: string | null;
  speaker?: string | null;
  speaker_label?: string | null;
  speaker_confirmed?: boolean;
  text_corrected?: boolean;
  has_audio: boolean;
}

export interface RecordingSegmentsResponse {
  audio_started_at?: string | null;
  audio_duration_s?: number | null;
  items: RecordingSegment[];
  has_more: boolean;
  offset: number;
  next_offset?: number | null;
  timezone?: string;
}

export interface RecordingStatus {
  ready: boolean;
  version?: string;
  paused_reason?: string | null;
  source_name?: string;
  server_time?: string;
  server_time_ms?: number;
  timezone?: string;
  code?: string;
  error?: string;
}

export interface RecordingPrepareResponse {
  missing_dependency?: boolean;
  ok: boolean;
  recording_ready: boolean;
  transcription_enabled: boolean;
  voiceprint_enabled: boolean;
  asr_ready: boolean;
  voiceprint_ready: boolean;
  preparing: boolean;
}

export interface RecordingUploadHeaders {
  recordingId: string;
  recordedAtMs: number;
  deviceNowMs?: number;
  sourceName?: string;
  extra?: Record<string, string>;
}

export interface RecordingUploadResult {
  ok: boolean;
  status: number;
  idempotent?: boolean;
}

export interface RecordingAudioResult {
  status: number;
  contentType: string;
  contentRange: string | null;
  acceptRanges: string | null;
  data: ArrayBuffer;
}

export interface DeleteRecordingResult {
  ok: boolean;
  id: number;
  source: string;
  deleted_segments: number;
  audio_file_deleted: boolean;
  audio_file_missing: boolean;
}

export interface OrganizeQueueItem {
  id: string;
  kind: string;
  label: string;
  target?: string | null;
  trigger: "manual" | "auto" | string;
  status:
    | "queued"
    | "running"
    | "paused"
    | "cancelling"
    | "completed"
    | "failed"
    | "cancelled"
    | string;
  paused: boolean;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
  detail?: string | null;
  error?: string | null;
}

export interface OrganizeQueueStatus {
  max_concurrency: number;
  running: number;
  queued: number;
  paused: number;
  all_paused: boolean;
  items: OrganizeQueueItem[];
  pending?: number;
  busy?: boolean;
  enabled?: boolean;
}

export interface ApiErrorShape {
  status: number;
  code: string;
  message: string;
  params: Record<string, unknown>;
  retry: boolean;
  body: Record<string, unknown>;
}

export class ApiError extends Error implements ApiErrorShape {
  status: number;
  body: Record<string, unknown>;
  code: string;
  params: Record<string, unknown>;
  retry: boolean;

  constructor(status: number, body: Record<string, unknown> | null) {
    const msg =
      (body && typeof body.error === "string" && body.error) ||
      (body && typeof body.detail === "string" && body.detail) ||
      (body && typeof body.message === "string" && body.message) ||
      `HTTP ${status}`;
    super(msg);
    this.name = "ApiError";
    this.status = status;
    this.body = body ?? {};
    this.code = typeof this.body.code === "string" ? this.body.code : "";
    this.params =
      this.body.params && typeof this.body.params === "object"
        ? (this.body.params as Record<string, unknown>)
        : {};
    this.retry = typeof this.body.retry === "boolean" ? this.body.retry : status >= 500;
  }

  toJSON(): ApiErrorShape {
    return {
      status: this.status,
      code: this.code,
      message: this.message,
      params: this.params,
      retry: this.retry,
      body: this.body,
    };
  }
}

export function isSessionRequired(err: unknown): boolean {
  return err instanceof ApiError && err.status === 401 && err.code === "session_required";
}

export function isTokenRequired(err: unknown): boolean {
  return err instanceof ApiError && err.status === 401 && err.code === "token_required";
}

export function isConsentRequired(err: unknown): boolean {
  return err instanceof ApiError && err.status === 400 && err.code === "consent_required";
}

export function isPermissionDenied(err: unknown): boolean {
  return err instanceof ApiError && err.status === 403;
}

export function isEndpointUnavailable(err: unknown): boolean {
  return err instanceof ApiError && (err.status === 404 || err.status === 405 || err.status === 501);
}

export function isUpstreamFailure(err: unknown): boolean {
  return err instanceof ApiError && err.status === 402
    ? false
    : err instanceof ApiError && err.status === 502;
}

export function isVersionConflict(err: unknown): boolean {
  if (!(err instanceof ApiError)) return false;
  if (err.status === 409) return true;
  const msg = `${err.code} ${err.message}`;
  return /version|版本|变化|冲突|conflict|stale/i.test(msg);
}

export interface ModelConfiguredFlags {
  ask: boolean;
  organize: boolean;
  summary: boolean;
}

export interface AskSourceItem {
  id: string;
  kind: string;
  title?: string;
  text: string;
  source: string;
  time: string;
}

export interface AskHistoryItem {
  role: "user" | "assistant" | string;
  content: string;
}

export interface AskResponse {
  answer: string;
  sources: AskSourceItem[];
  model?: string;
  used_llm: boolean;
}

export interface LlmConfigInput {
  slot?: "primary" | "backup";
  provider: string;
  model?: string;
  base_url?: string;
  api_key?: string;
  consent?: boolean;
}

export interface LlmConfigResult {
  ok: boolean;
  slot?: "primary" | "backup";
  configured: boolean;
  provider: string;
  model: string;
  base_url: string;
  has_api_key: boolean;
}

export interface LlmBackupStatus {
  configured: boolean;
  enabled: boolean;
  state: "saved" | "disabled" | "unset" | "corrupt" | string;
  provider: string;
  model: string;
  base_url: string;
  is_local: boolean;
  requires_consent: boolean;
  consent: boolean;
  has_api_key: boolean;
  error: string | null;
}

export interface LlmStatusResponse {
  configured: boolean;
  enabled: boolean;
  state: "saved" | "env" | "disabled" | "unset" | "corrupt" | string;
  provider: string;
  model: string;
  base_url: string;
  is_local: boolean;
  requires_consent: boolean;
  consent: boolean;
  has_api_key: boolean;
  used_by: string[];
  error: string | null;
  backup?: LlmBackupStatus;
}

export interface LlmTestResult {
  ok: boolean;
  reply: string;
  model: string;
}

export interface OrganizeTriggerResult {
  ok: boolean;
  created_memories: number;
  pending: number;
  status: OrganizeQueueStatus | string;
}

export interface TokenSyncPolicy {
  sync_on_turn: boolean;
  sync_scheduled: boolean;
  schedule_times: string[];
  history_backfill_days: number;
  backfill_pending?: boolean;
  schedule_pending?: boolean;
  last_acked_at?: string | null;
}

export interface TokenCreateInput {
  agent_usage?: string;
  name: string;
  scopes: string[];
  client?: string;
  display_name?: string;
  sources?: string[];
  sync_policy?: TokenSyncPolicy;
  agent_id?: string;
}

export interface TokenCreateResult {
  ok: boolean;
  name: string;
  token: string;
  scopes: string[];
  sync_policy?: TokenSyncPolicy;
  agent_id?: string;
  attachment_id?: string;
}

export interface CoreStatusResponse {
  status?: {
    low_power?: boolean;
    version?: string;
    core_version?: string;
    release_version?: string;
    web_build?: string | null;
    mobile_build?: string | null;
    update_capabilities?: UpdateCapabilities;
    [key: string]: unknown;
  };
  version?: string;
  core_version?: string;
  release_version?: string;
  web_build?: string | null;
  mobile_build?: string | null;
  update_capabilities?: UpdateCapabilities;
  runtime?: string;
  instance_id?: string;
  require_token?: boolean;
  external_access?: boolean;
  advertised_urls?: string[];
  model_configured?: ModelConfiguredFlags;
  counts?: Record<string, number>;
  host?: HostCapabilities | Record<string, unknown>;
  access?: Record<string, unknown>;
  low_power?: boolean;
  [key: string]: unknown;
}

export function isLlmNotConfigured(err: unknown): boolean {
  return err instanceof ApiError && err.code === "llm_not_configured";
}

export interface AndroidBridgeStateShape {
  active_target?: string;
  active_target_id?: string;
  instance_id?: string;
  rust_server_available?: boolean;
  local_auth_ready?: boolean;
  loopback_url?: string;
  recording_queue_count?: number;
  recording_queue_bytes?: number;
  recording_queue_bytes_limit?: number;
  recording_state?: "idle" | "recording" | "paused" | "interrupted" | "error" | string;
  recording_clips?: number;
  recording_queued?: number;
  external_access?: boolean;
  advertised_urls?: string[];
  low_power?: boolean;
  battery_pct?: number;
  asr_model_status?: "ready" | "missing_model" | "checksum_mismatch" | string;
  speaker_model_status?: "ready" | "missing_model" | string;
}

export interface AndroidBridgeLike {
  getState?: () => string;
  getLocalConsoleToken?: () => string;
  refreshLocalConsoleToken?: () => string;
}

// ---------------------------------------------------------------------------
// Projects, Turns, Progress & Organized Summaries
// ---------------------------------------------------------------------------

export type ProjectBindingKind = "repo" | "workspace" | "alias";

export interface ProjectBinding {
  id: number;
  project_id: string;
  kind: ProjectBindingKind | string;
  value: string;
  normalized: string;
  device_id: string;
  confirmed: boolean;
  created_at: string;
}

export interface ProjectRecord {
  id: string;
  display_name: string;
  status: string;
  manual_notes: string;
  manual_override: boolean;
  bindings: ProjectBinding[];
  created_at: string;
  updated_at: string;
}

export interface ProjectListResponse {
  items: ProjectRecord[];
}

export interface CreateProjectInput {
  id: string;
  display_name: string;
  status?: string;
  manual_notes?: string;
  repo?: string;
  workspace_path?: string;
  device_id?: string;
}

export interface UpdateProjectInput {
  display_name?: string;
  status?: string;
  manual_notes?: string;
}

export interface AddProjectBindingInput {
  kind: ProjectBindingKind;
  value: string;
  device_id?: string;
  manual?: boolean;
}

export interface RemoveBindingResult {
  ok: boolean;
  removed: boolean;
}

export interface ProjectQueryInput {
  project_id?: string;
  name?: string;
  repo?: string;
  workspace_path?: string;
  device_id?: string;
}

export interface ProjectResolution {
  status: "matched" | "ambiguous" | "unmatched" | string;
  match_reason: string;
  project: ProjectRecord | null;
  candidates: ProjectRecord[];
}

export interface MergeProjectsInput {
  source_project_id: string;
  target_project_id: string;
}

export interface ProjectMergeReceipt {
  merge_id: number;
  source_project_id: string;
  target_project_id: string;
  source_display_name: string;
  target_display_name: string;
  merged_at: string;
  undone_at: string | null;
  moved_materials: number;
  moved_todos: number;
  moved_changes: number;
  moved_bindings: number;
  moved_links: number;
}

export interface TurnPayload {
  user: string;
  reply?: string;
  /** Optional provenance marker; defaults to `"original"` on the Rust backend. */
  source?: "original" | "paraphrase" | string;
  id?: string;
  [key: string]: unknown;
}

export interface ProjectTurnItem {
  material_id: string;
  text: string;
  turn: TurnPayload;
  source: string;
  session_id: string;
  session_title?: string | null;
  occurred_at: string | null;
  received_at: string;
  time_source: "occurred_at" | "received_at_fallback" | string;
}

export interface ProjectTurnsQueryParams {
  hybrid?: boolean;
  limit?: number;
  cursor?: string;
  order?: "asc" | "desc";
  agent?: string;
  session_id?: string;
  since?: string;
  until?: string;
  q?: string;
}

export interface ProjectTurnsResponse {
  search_mode?: "hybrid" | "exact";
  project_id: string | null;
  items: ProjectTurnItem[];
  turns?: ProjectTurnItem[];
  user_inputs: ProjectTurnItem[];
  has_more: boolean;
  next_cursor: string | null;
  order: "asc" | "desc" | string;
}

export interface ProjectSummaryRecord {
  scope: string;
  project_id: string | null;
  summary: string;
  overview: string;
  progress: string[];
  decisions: string[];
  handoff_context: string;
  covered_seq: number;
  covered_material_ids: string[];
  source_set: string[];
  model_id: string;
  status: string;
  last_error: string | null;
  manual_notes: string;
  updated_at: string;
  unorganized_turns: number;
}

export interface ProjectProgress {
  open_todos?: TodoItem[];
  done_todos?: TodoItem[];
  total_todos?: number;
  recent_progress?: unknown[];
  completed?: unknown[];
  next?: unknown[];
  blockers?: unknown[];
  [key: string]: unknown;
}

export type ProjectSummaryStatus =
  | "ready"
  | "restricted_fallback"
  | "not_organized"
  | "project_summary_only"
  | string;

export type ProjectHandoffMode = "organized_and_raw" | "raw_only" | string;

export interface ProjectSessionItem {
  session_id: string;
  agent: string;
  title?: string | null;
  first_user_preview?: string | null;
  latest_user_preview?: string | null;
  turn_count?: number;
  topic?: string;
  material_id?: string;
  latest_material_id?: string;
  occurred_at?: string | null;
  received_at?: string;
  latest_occurred_at?: string | null;
  latest_received_at?: string;
  time_source?: string;
  material?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface ProjectSessionsQueryParams {
  agent?: string;
  session_id?: string;
  since?: string;
  query?: string;
  limit?: number;
  cursor?: string;
}

export interface ProjectSessionsResponse {
  items: ProjectSessionItem[];
  has_more: boolean;
  next_cursor: string | null;
}

export interface ProjectScopeContext {
  mode: "project" | "agent" | "session" | string;
  session_id: string | null;
  agent: string | null;
}

export interface ProjectSharedContext {
  scope: "project" | string;
  organized_summary: ProjectSummaryRecord | Record<string, unknown> | null;
  summary_status: ProjectSummaryStatus;
  unorganized_turns: number;
  progress: ProjectProgress;
  sessions: ProjectSessionItem[];
}

export interface ProjectSessionContext {
  scope: "session" | "agent" | string;
  session_id: string | null;
  agent: string | null;
  turns: ProjectTurnItem[];
  has_more_turns: boolean;
  turns_cursor: string | null;
  facts: Record<string, unknown>;
  todos: ProjectProgress;
}

export interface ProjectTurnReport {
  project_id: string;
  session_id: string;
  message_id: string;
  occurred_at?: string;
  known_policy_version?: string;
  turn: { user: string; reply: string; source?: "original" | "paraphrase" };
}

export interface ReportReceipt {
  ok: true;
  material_id: string;
  duplicate: boolean;
  source: string;
  [key: string]: unknown;
}

export interface ProjectDetailResponse {
  /** Visible dialogue turns matching the project, source and session filters. */
  total_turns?: number;
  /** Page backward via recall with mode=recent, order=desc and cursor=turns_cursor. */
  history_sample?: {
    incomplete: boolean;
    backfill: string | null;
  };
  /** Sample only. user_offset counts Unicode characters before the excerpt. */
  older_user_inputs?: Array<Omit<ProjectTurnItem, "text"> & { truncated: boolean; user_offset?: number }>;
  project: ProjectRecord | Record<string, unknown>;
  scope_context?: ProjectScopeContext;
  sessions?: ProjectSessionItem[];
  session_context?: ProjectSessionContext | null;
  project_shared?: ProjectSharedContext;
  progress: ProjectProgress;
  recent_turns: ProjectTurnItem[];
  has_more_turns: boolean;
  turns_cursor: string | null;
  organized_summary: ProjectSummaryRecord | Record<string, unknown> | null;
  summary_status: ProjectSummaryStatus;
  unorganized_turns: number;
  handoff_mode: ProjectHandoffMode;
  [key: string]: unknown;
}

export interface ProjectOrganizeOutcome {
  project_id: string;
  scope: string;
  status: "organized" | "skipped_no_new_materials" | "failed" | string;
  covered_seq: number;
  processed_materials: number;
  model_id: string | null;
  error: string | null;
}

// ---------------------------------------------------------------------------
// Todos (shared with project progress)
// ---------------------------------------------------------------------------

export interface TodoItem {
  voice_review_required?: boolean;
  id: string;
  title: string;
  project_id?: string | null;
  due?: string | null;
  status: "open" | "done" | "cancelled" | string;
  notes?: string | null;
  message_id?: string | null;
  material_id?: string | null;
  created_material_id?: string | null;
  result_material_id?: string | null;
  version?: number;
  source?: string;
  created_at?: string;
  updated_at?: string;
  [key: string]: unknown;
}

export interface TodoQueryParams {
  project_id?: string;
  status?: string;
}

export interface TodoSuggestion {
  id: string;
  origin: "voice";
  audio_id?: number | null;
  has_audio?: boolean;
  start_seconds?: number | null;
  speaker_label?: string | null;
  speaker_confirmed?: boolean;
  memory_id: string;
  segment_id: number;
  title: string;
  source: string;
  time: string | null;
  quote: string;
}

export interface TodoListResponse {
  suggestions?: TodoSuggestion[];
  count: number;
  items: TodoItem[];
}

export interface CreateTodoInput {
  title: string;
  project_id?: string;
  due?: string;
  notes?: string;
  message_id?: string;
  material_id?: string;
}

export interface UpdateTodoInput {
  status?: string;
  version: number;
  title?: string;
  due?: string | null;
  project_id?: string;
  notes?: string;
  message_id?: string;
  material_id?: string;
}

export interface TranscriptionFailureItem {
  audio_id: number;
  failed_at: string;
  stage: string;
}

export interface TranscriptionFailuresResponse {
  items: TranscriptionFailureItem[];
}

export interface TranscriptionRetryResult {
  queued: boolean;
}

export interface TodoMutationResult {
  ok: boolean;
  duplicate: boolean;
  todo: TodoItem;
}

// ---------------------------------------------------------------------------
// Low Power / Plugin Config & Planning / Semantic Reindex
// ---------------------------------------------------------------------------

export interface LowPowerStatus {
  low_power: boolean;
  background_tasks: string[];
  paused_tasks: string[];
}

export interface PluginConfigResponse {
  plugin_id: string;
  config: Record<string, unknown>;
  schema: Record<string, unknown> | Array<Record<string, unknown>>;
}

export interface PluginConfigUpdateResult {
  ok: boolean;
  plugin_id: string;
  config: Record<string, unknown>;
}

export type PowerPreference = "low_power" | "balanced" | "performance";

export interface SelectionPreferences {
  power_preference?: PowerPreference;
  allow_remote_fallback?: boolean;
  cloud_consent?: boolean;
  preferred_components?: string[];
}

export interface PluginPlanRequest extends SelectionPreferences {
  capability_id?: string;
}

export type PluginPlanInput = PluginPlanRequest;

export interface PluginPlanResponse {
  selection: Record<string, unknown> | null;
  candidates: Array<Record<string, unknown>>;
}

export interface IndexBatchReport {
  indexed: number;
  pruned_stale: number;
  cleaned_old_model: number;
  skipped: boolean;
  model_signature: string;
}

// ---------------------------------------------------------------------------
// Rules / Health / Audit / Listening / Devices / Voiceprint
// ---------------------------------------------------------------------------

export interface McpGuidance {
  zh: string;
  en: string;
}

export interface RulePackage {
  schema: 1;
  edition: number;
  project_organize: string;
  voice_summarize: string;
  profile: string;
  recent_focus: string;
  commitments: string;
  local_project: string;
  local_voice: string;
  guidance?: Record<string, string>;
}

export interface RuleEnvelope {
  payload: string;
  sha256: string;
  signature?: string;
}

export interface RulesBundle {
  package: RulePackage;
  previous_edition: number | null;
  builtin_edition: number;
  version: number;
  project_organize: string;
  voice_summarize: string;
  mcp_guidance: McpGuidance;
  customized_keys: string[];
  digest: string;
  updated_at: string | null;
  updated_by: string | null;
  permissions_note: string;
}

export interface RulesPatch {
  project_organize?: string;
  voice_summarize?: string;
  mcp_guidance?: McpGuidance;
}

export interface RulesRevision {
  version: number;
  updated_at: string;
  actor: string;
  reason: string;
  changed_keys: string[];
  digest: string;
  project_organize: string;
  voice_summarize: string;
  mcp_guidance: McpGuidance;
}

export interface RulesResponse {
  update_configured: boolean;
  rules: RulesBundle;
  history?: RulesRevision[];
}

export interface UpdateRulesInput {
  package?: RuleEnvelope;
  restore_package?: "previous" | "builtin";
  expected_version: number;
  patch?: RulesPatch;
  reset?: boolean;
  key?: "project_organize" | "voice_summarize" | "mcp_guidance" | string;
  reason?: string;
}

export interface HealthAlert {
  id: string;
  code: string;
  severity: "info" | "warning" | "error" | string;
  message: string;
  detail_json: string;
  status: "active" | "acked" | "snoozed" | "resolved" | string;
  version: number;
  snoozed_until: string | null;
  created_at: string;
  updated_at: string;
  resolved_at: string | null;
}

export interface HealthResponse {
  alerts: HealthAlert[];
  checks: Record<string, unknown>;
}

export interface RespondHealthInput {
  version: number;
  action: "ack" | "snooze";
  snooze_minutes?: number;
}

export interface AuditEntry {
  id: number;
  actor: string;
  action: string;
  target: string;
  detail: string;
  created_at: string;
}

export interface AuditLogResponse {
  items: AuditEntry[];
  limit: number;
  offset: number;
}

export interface ListeningStatus {
  paused: boolean;
  reason: string | null;
}

export interface DeviceRecord {
  id: string;
  name: string;
  kind: string;
  source_name: string;
  status: "active" | "removed" | string;
  created_at: string;
  updated_at: string;
  removed_at: string | null;
}

export interface DeviceListResponse {
  items: DeviceRecord[];
}

export interface RegisterDeviceInput {
  id?: string;
  name: string;
  kind: string;
  source_name?: string;
}

export interface RemoveDeviceResult {
  ok: boolean;
  removed: boolean;
}

export interface VoiceprintProfile {
  id: string;
  label: string;
  has_sample?: boolean;
  /** The primary sample has the profile ID. Other IDs address individual additions. */
  samples?: Array<{
    id: string;
    source?: string | null;
    device_kind?: string | null;
    created_at: string;
  }>;
  source?: string | null;
  device_kind?: string | null;
  provider: string;
  embedding_dim: number;
  created_at: string;
  updated_at: string;
}

export interface VoiceprintStatus {
  history_available?: boolean;
  diarization_loaded?: boolean;
  available?: boolean;
  installed?: boolean;
  loaded?: boolean;
  provider?: string;
  asset_bytes?: number;
  profiles?: VoiceprintProfile[];
  pending_count?: number;
  [key: string]: unknown;
}

export interface VoiceSampleText {
  sample_text: string;
}

export interface VoiceSampleReceipt {
  recording_id?: string;
  ok: true;
  pending_id: string;
  source: string;
  duration_ms: number;
}

export interface PendingVoiceprint {
  duplicate_clip?: boolean;
  id: string;
  segment_id: number | null;
  /** A nonempty source identifies a dedicated device sample. */
  source?: string;
  device_kind?: string;
  duration_ms?: number;
  candidate_label: string;
  confidence: number | null;
  status: "pending" | "confirmed" | "rejected" | string;
  resolved_label: string | null;
  created_at: string;
  resolved_at: string | null;
}

export interface PendingVoiceprintListResponse {
  items: PendingVoiceprint[];
}

export type ResolvePendingVoiceprintInput =
  | { action: "confirm"; speaker_label?: string; replace_profile_id?: string }
  | { action: "append"; speaker_label: string; append_profile_id: string }
  | { action: "reject" };

export interface ForgetVoiceprintResult {
  ok: boolean;
  removed: boolean;
}

// ---------------------------------------------------------------------------
// Connections / Tokens / OAuth / Agent Policy
// ---------------------------------------------------------------------------

export type NonProjectVisibility =
  | "owner_all"
  | "cross_source"
  | "allowed_sources"
  | "own_only"
  | "none"
  | string;

export interface TokenRecord {
  id: number;
  name: string;
  scopes: string[];
  client: string;
  via: string;
  created_at: string;
  revoked_at: string | null;
  display_name: string;
  allowed_sources: string[] | null;
  non_project_visibility?: NonProjectVisibility;
  sync_policy?: TokenSyncPolicy;
  paused?: boolean;
}

export interface TokenListResponse {
  oauth_labels?: Record<number, { client_name: string; callback_host: string }>;
  tokens: TokenRecord[];
}

export interface TokenRevokeResult {
  ok: boolean;
  name: string;
}

export interface UpdateTokenInput {
  scopes?: string[];
  /** Pass `null` explicitly to clear source restrictions back to unrestricted; omit to keep current. */
  allowed_sources?: string[] | null;
  display_name?: string;
  sync_policy?: TokenSyncPolicy;
}

export interface UpdateTokenResult {
  token: TokenRecord;
}

export interface RotateTokenResult {
  token: TokenRecord;
  new_token: string;
}

export interface ConnectionClientInfo {
  id: string;
  label: string;
  category: string;
  format: string;
  transports: string[];
  default_transport: string;
  config_path: string;
  description: string;
}

export interface GroupCenterEndpoint {
  member_id?: string;
  instance_id: string;
  display_name: string;
  is_local: boolean;
  online: boolean;
  last_seen_at?: string | null;
  addresses: Array<{
    url: string;
    kind: "loopback" | "lan_http" | "tailscale_private" | "tailscale_funnel" | "public_https" | "unknown" | string;
  }>;
}

export interface ConnectionOptions {
  agent_access?: boolean;
  clients: ConnectionClientInfo[];
  mcp_http?: Record<string, unknown> | boolean;
  mcp_stdio_bridge?: Record<string, unknown> | boolean;
  skill_http?: Record<string, unknown> | boolean;
  oauth_issuers?: string[];
  oauth?: Record<string, unknown> | boolean;
  center_group_joined?: boolean;
  group_centers?: GroupCenterEndpoint[];
  scopes?: string[];
  [key: string]: unknown;
}

export interface RenderConnectionConfigInput {
  client: string;
  url?: string;
  transport?: "http" | "stdio" | string;
}

export interface RenderedClientConfig {
  client: string;
  label: string;
  transport: string;
  format: string;
  mcp_url: string;
  api_base_url: string;
  config_path: string;
  content: string;
  cli_command?: string;
  stdio_config?: string;
  deeplink?: string;
  python_snippet?: string;
  curl_snippet?: string;
  env_var: string;
  env_setup_posix: string;
  env_setup_powershell: string;
  auth_note: string;
  probe_tool: string;
  notes: string[];
}

export interface RegisterOAuthClientInput {
  client_id?: string;
  issuer?: string;
  token_id: number;
  redirect_uri: string;
}

export interface RegisterOAuthClientResult {
  issuer?: string;
  client_id: string;
  approval_secret?: string;
  expires_in: number;
}

export interface OAuthConsent {
  allowed_sources?: string[] | null;
  linked_grant?: { token_id: number; allowed_sources: string[] | null };
  client_id: string;
  client_name: string;
  issuer: string;
  redirect_uri: string;
  expires_in: number;
  scopes: string[];
}

export interface OAuthClientList extends Record<string, unknown> {
  window?: string;
  dynamic_registrations?: string;
  manual_registrations?: string;
  clients: Array<{
    client_id: string;
    token_id: number;
    issuer?: string;
    redirect_uri: string;
    authorized?: boolean;
  }>;
}

export interface DeleteOAuthClientResult {
  ok: boolean;
  revoked: boolean;
}

export interface AgentPolicy {
  zh: string;
  en: string;
  sync_on_turn: boolean;
  schedule_times: string[];
}

// ---------------------------------------------------------------------------
// Backups
// ---------------------------------------------------------------------------

export interface BackupCounts {
  memories: number;
  segments: number;
  audio: number;
  agent_materials: number;
  agent_todos: number;
  tokens: number;
}

export interface BackupManifest {
  includes_audio?: boolean;
  backup_id: string;
  filename: string;
  path: string;
  created_at: string;
  schema_version: number;
  size_bytes: number;
  sha256: string;
  instance_id: string;
  secrets_included: boolean;
  counts: BackupCounts;
}

export interface BackupListResponse {
  items: BackupManifest[];
}

export interface VerifyBackupInput {
  filename?: string;
  path?: string;
}

export interface BackupVerification {
  includes_audio?: boolean;
  path: string;
  schema_version: number;
  instance_id: string;
  size_bytes: number;
  sha256: string;
  checksum_matched: boolean | null;
  quick_check_ok: boolean;
  foreign_key_ok: boolean;
  counts: BackupCounts;
}

// ---------------------------------------------------------------------------
// One-Time Cross-Device Pairing Links
// ---------------------------------------------------------------------------

export type PairingPurpose =
  | "mobile_client"
  | "device_record"
  | "desktop_recorder";

export interface PairingLinkCreateInput {
  /** Explicit owner-only mobile management grant. Omit scopes and allowed_sources. */
  management?: boolean;
  purpose: PairingPurpose;
  name?: string;
  display_name?: string;
  scopes?: string[];
  allowed_sources?: string[];
  ttl_secs?: number;
  base_url?: string;
}

export interface PairingLinkRecord {
  id: string;
  instance_id: string;
  purpose: PairingPurpose | string;
  name: string;
  display_name: string;
  scopes: string[];
  allowed_sources?: string[] | null;
  expires_at: string;
  created_at: string;
  claimed_at?: string | null;
  cancelled_at?: string | null;
  claimed_token_id?: number | null;
  status?: "active" | "claimed" | "cancelled" | "expired" | string;
}

export interface PairingLinkCreateResult {
  id: string;
  url: string;
  secret?: string;
  instance_id: string;
  purpose: PairingPurpose | string;
  name?: string;
  display_name?: string;
  scopes: string[];
  allowed_sources?: string[] | null;
  expires_at: string;
  created_at?: string;
  ttl_secs?: number;
}

export interface PairingLinkListResponse {
  items: PairingLinkRecord[];
}

export interface PairingLinkCancelResult {
  ok: boolean;
  cancelled?: boolean;
  id?: string;
}

export interface PairingPreviewResult {
  valid: boolean;
  /** Server disclosure only. Effective access comes from get_my_permissions. */
  grants_owner?: boolean;
  id?: string;
  instance_id?: string;
  purpose?: PairingPurpose | string;
  display_name?: string;
  scopes?: string[];
  allowed_sources?: string[] | null;
  expires_at?: string;
  reason?: "invalid" | "claimed" | "cancelled" | "expired" | "instance_mismatch" | string;
  error?: string;
  code?: string;
}

export interface PairingClaimInput {
  secret: string;
  expected_purpose?: PairingPurpose | string;
  expected_instance_id?: string;
  device_name?: string;
}

export interface PairingClaimResult {
  ok: boolean;
  link_id?: string;
  token: string;
  token_id?: number;
  token_name?: string;
  name?: string;
  display_name?: string;
  instance_id: string;
  purpose: PairingPurpose | string;
  scopes: string[];
  allowed_sources?: string[] | null;
  claimed_at?: string;
}

// ---------------------------------------------------------------------------
// Feature & Model Resource Packs Lifecycle
// ---------------------------------------------------------------------------

export interface ResourcePackVersion {
  version: string;
  kind?: string;
  status?: string;
  size_bytes?: number;
  sha256?: string;
  engine?: string;
  platform?: string;
  active?: boolean;
  previous?: boolean;
  in_use?: boolean;
  installed_at?: string;
  source?: string;
  path?: string;
}

export interface ResourcePackRecord {
  id: string;
  version?: string;
  kind?: string;
  label?: string;
  engine?: string;
  platform?: string;
  size_bytes?: number;
  sha256?: string;
  bundled?: boolean;
  enabled?: boolean;
  ready?: boolean;
  loaded?: boolean;
  running?: boolean;
  missing_model?: boolean;
  state?: string;
  active_version?: string | null;
  previous_version?: string | null;
  last_error?: string | null;
  versions?: ResourcePackVersion[];
  references?: string[];
  preserves?: string[];
  [key: string]: unknown;
}

export interface ResourcePointerRecord {
  id: string;
  active_version?: string | null;
  previous_version?: string | null;
  updated_at?: string;
  [key: string]: unknown;
}

export interface ResourceRefRecord {
  resource_id: string;
  version: string;
  consumer_id: string;
  created_at?: string;
  [key: string]: unknown;
}

export interface ResourceListResponse {
  platform?: string;
  arch?: string;
  resources_dir?: string;
  trusted_key_ids?: string[];
  trusted_keys?: string[];
  packs?: ResourcePackRecord[];
  /** Live Rust `ResourcesReport` returns an array; map form kept optional for legacy mocks. */
  pointers?: ResourcePointerRecord[] | Record<string, ResourcePointerRecord>;
  /** Live Rust `ResourcesReport` returns an array; map form kept optional for legacy mocks. */
  refs?: ResourceRefRecord[] | Record<string, string[]>;
  discovered_local?: Array<Record<string, unknown>>;
  items?: ResourcePackRecord[];
  host?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface ResourceManifestPayload {
  id: string;
  version: string;
  kind?: string;
  engine?: string;
  platform?: string;
  arch?: string;
  size_bytes?: number;
  sha256: string;
  key_id?: string;
  signature?: string;
  min_core_version?: string;
  [key: string]: unknown;
}

export interface ResourceCheckReason {
  code: string;
  field: string;
  message: string;
}

export interface ResourceCheckInput {
  manifest: ResourceManifestPayload | Record<string, unknown>;
  actual_sha256?: string;
  available_bytes?: number;
  supported_engines?: string[];
  require_signature?: boolean;
}

export interface ResourceCheckResult {
  accepted: boolean;
  ok?: boolean;
  signature_verified?: boolean;
  digest_verified?: boolean;
  platform?: string;
  arch?: string;
  reasons?: ResourceCheckReason[];
  check_implemented?: boolean;
  compatible?: boolean;
  id?: string;
  version?: string;
  reason?: string;
  code?: string;
  error?: string;
  message?: string;
  [key: string]: unknown;
}

export interface ResourceInstallInput {
  manifest: ResourceManifestPayload | Record<string, unknown>;
  payload_base64?: string;
  payload_text?: string;
  local_dir?: string;
  available_bytes?: number;
  supported_engines?: string[];
  [key: string]: unknown;
}

export interface ResourceInstallResult {
  ok: boolean;
  id?: string;
  version?: string;
  kind?: string;
  active_version?: string | null;
  previous_version?: string | null;
  install_path?: string;
  signature_verified?: boolean;
  /** Number of stale vector rows cleared on model switch (Rust `usize`). */
  cleared_stale_vectors?: number;
  model_signature?: string;
  error?: string;
  message?: string;
  [key: string]: unknown;
}

export interface ResourceDownloadInput {
  manifest: ResourceManifestPayload | Record<string, unknown>;
  url: string;
  max_bytes?: number;
  timeout_secs?: number;
  available_bytes?: number;
  supported_engines?: string[];
  [key: string]: unknown;
}

export interface ResourceDownloadResult extends ResourceInstallResult {
  url?: string;
  resumed_from_bytes?: number;
  downloaded_bytes?: number;
  total_bytes?: number;
  fallback_reset?: boolean;
  sha256?: string;
}

export interface ResourceRollbackResult {
  ok: boolean;
  id?: string;
  active_version?: string | null;
  previous_version?: string | null;
  /** Number of stale vector rows cleared on rollback (Rust `usize`). */
  cleared_stale_vectors?: number;
  message?: string;
  [key: string]: unknown;
}

export interface ResourceDeleteResult {
  ok: boolean;
  deleted?: boolean;
  id?: string;
  version?: string;
  freed_bytes?: number;
  preserves?: string[];
  message?: string;
  [key: string]: unknown;
}

// ---------------------------------------------------------------------------
// Guided Use: Model Catalog, Prepare Jobs, Voiceprint Enroll, Retranscribe,
// Segment Edit, Guided Settings, Watchlist, Network & Tailscale Funnel
// ---------------------------------------------------------------------------

export type ResourceModelSourceStatus =
  | "installed"
  | "reusable_local"
  | "official_catalog_pending_url"
  | "downloadable"
  | string;

export interface ResourceCatalogModel {
  id: string;
  version: string;
  kind: string;
  engine: string;
  name: string;
  description: string;
  languages: string[];
  platform: string;
  arch: string;
  size_bytes: number;
  download_url?: string | null;
  source_status: ResourceModelSourceStatus;
  installed: boolean;
  reusable: boolean;
  recommended: boolean;
  note?: string | null;
}

export interface ResourceCatalogResponse {
  platform: string;
  arch: string;
  language: string;
  free_bytes: number;
  models: ResourceCatalogModel[];
}

export type ResourceJobStatus =
  | "queued"
  | "running"
  | "succeeded"
  | "failed"
  | "skipped"
  | "needs_config"
  | string;

export interface ResourceJob {
  id: string;
  feature: string;
  resource_id: string;
  status: ResourceJobStatus;
  downloaded_bytes: number;
  total_bytes: number;
  message: string;
  error?: string | null;
  updated_at: string;
}

export interface ResourceJobsResponse {
  jobs: ResourceJob[];
}

export type PrepareFeatureKind = "recording" | "semantic" | "organize";

export interface PrepareFeatureInput {
  feature: PrepareFeatureKind;
  manifest?: ResourceManifestPayload;
  url?: string;
}

export interface PrepareFeatureResponse {
  missing_dependency?: boolean;
  ok: boolean;
  feature: PrepareFeatureKind | string;
  ready: boolean;
  asr_ready?: boolean;
  transcription_enabled?: boolean;
  voiceprint_enabled?: boolean;
  preparing?: boolean;
  voiceprint_ready?: boolean;
  auto_organize?: boolean;
  bound_ollama_model?: string | null;
  jobs: ResourceJob[];
  catalog?: ResourceCatalogResponse;
  next_step:
    | "ready"
    | "install_asr_model"
    | "install_local_embedding"
    | "configure_llm"
    | string;
}

export interface EnrollVoiceprintInput {
  append_profile_id?: string;
  create_only?: boolean;
  label: string;
  wav_base64?: string;
  recording_id?: number;
}

export interface EnrollVoiceprintResult {
  ok: boolean;
  profile: VoiceprintProfile;
}

export interface CloudSpeechDraft {
  base_url: string;
  api_key?: string;
  cloud_consent: true;
}

export interface RetranscribeRecordingInput {
  provider?: "local" | "cloud";
  cloud_consent?: boolean;
  base_url?: string;
  model?: string;
  api_key?: string;
  language?: string;
}

export interface RetranscribeRecordingResult {
  ok: boolean;
  recording_id: number;
  provider: "local" | "cloud" | string;
  segments_count: number;
  speaker_failed: boolean;
  utterances: Array<Record<string, unknown>>;
}

export interface EditSegmentInput {
  speaker_label?: string;
  expected?: { text: string; speaker_label?: string | null; speaker_confirmed: boolean };
  text: string;
  reason?: string;
}

export interface EditSegmentResult {
  ok: boolean;
  edit_id: number | string;
  segment: Record<string, unknown>;
}

export interface PeopleScopeSettings {
  todos: boolean;
  voice_organize: boolean;
  watchlist: boolean;
}

export interface GuidedSettings {
  auto_organize: boolean;
  item_wait_minutes: number;
  voice_silence_secs: number;
  audio_retention_days: number;
  people_scope: PeopleScopeSettings;
}

export interface WatchlistItem {
  id: string;
  kind: "todo" | "alert" | "memory" | string;
  title: string;
  summary: string;
  source_ref: string;
  created_at: string;
  severity: string;
}

export interface WatchlistResponse {
  items: WatchlistItem[];
}

export interface DismissWatchlistResult {
  ok: boolean;
  dismissed: boolean;
  id: string;
}

export interface TailscaleNetworkStatus {
  cli_installed: boolean;
  logged_in: boolean;
  backend_state: string;
  tailnet_dns_name: string | null;
  tailnet_ips: string[];
  funnel_enabled: boolean;
  funnel_urls: string[];
  serve_urls?: string[];
  guidance: string;
}

export interface NetworkStatusResponse {
  bind_host: string;
  bind_port: number;
  lan_ipv4s: string[];
  advertised_urls: string[];
  require_token: boolean;
  tailscale: TailscaleNetworkStatus;
}

export interface SaveAdvertisedUrlsResult {
  ok: boolean;
  advertised_urls: string[];
}

export interface FunnelConfigInput {
  enabled: boolean;
  public_access_consent: boolean;
}

export interface FunnelConfigResult {
  ok: boolean;
  enabled: boolean;
  funnel_url: string | null;
  message: string;
  tailscale: TailscaleNetworkStatus;
}

// ---------------------------------------------------------------------------
// Unified Context / MCP / Skill Operation Union
// ---------------------------------------------------------------------------

export type ContextOperation =
  | "get_handoff"
  | "report"
  | "query_facts"
  | "get_evidence"
  | "recall"
  | "list_changes"
  | "list_todos"
  | "create_todo"
  | "update_todo"
  | "get_my_permissions"
  | "list_agent_conversations"
  | "list_project_history"
  | "resolve_entity"
  | "link_evidence"
  | "list_linked_evidence"
  | "confirm_fact"
  | "update_fact"
  | "delete_fact"
  | "rename_project"
  | "merge_projects"
  | "delete_memory"
  | "restore_memory"
  | "get_health"
  | "respond_health"
  | "get_admin_log"
  | "update_connection"
  | "rotate_connection"
  | "get_organization_rules"
  | "save_organization_rules"
  | "set_general"
  | "plan_components"
  | "list_devices"
  | "remove_device"
  | "pause_listening"
  | "forget_voiceprint"
  | "search_transcript"
  | "get_transcripts"
  | "search_memories"
  | "get_settings"
  | "get_organize_status"
  | "organize_now"
  | "list_failed_materials"
  | "retry_material"
  | "get_connection_options"
  | "list_connections"
  | "list_agent_grants"
  | "revoke_connection"
  | "list_oauth_clients"
  | "delete_oauth_client"
  | "memory_history"
  | "update_memory"
  | "revert_memory"
  | "list_commitments"
  | "set_commitment_done"
  | "list_sources"
  | "get_conversation"
  | "get_status"
  | "ack_sync_status";

export interface PersonNote {
  id?: number;
  name: string;
  aliases: string[];
  note: string;
  confirmed?: boolean;
  updated_at?: string;
  previous_name?: string;
}

export interface GlossaryTerm {
  id?: number;
  term: string;
  aliases: string[];
  note: string;
  updated_at?: string;
}

export interface RecentFocusItem {
  title?: string;
  topic?: string;
  summary: string;
  status?: string;
  evidence_ids?: string[];
  updated_at?: string;
}

export interface RecentFocusResponse {
  updated_at?: string | null;
  items: RecentFocusItem[];
}

export interface CommitmentReview {
  memory_id: string;
  category: string;
  item_key: string;
  status: "open" | "completed" | "superseded" | string;
  evidence_memory_id?: string;
  reason?: string;
  reviewed_at?: string;
}

export interface CommitmentReviewsResponse {
  items: CommitmentReview[];
}

export interface OrganizeReviewResult {
  commitments_updated?: number;
  recent_focus_count?: number;
  reviewed_at?: string;
  [key: string]: unknown;
}

export interface UpdateCapabilities {
  configured: boolean;
  web_writable: boolean;
  mobile_writable: boolean;
  desktop_host_managed: boolean;
  deployment_mode: "desktop_managed" | "android_host" | "docker" | "standalone" | string;
}

export interface UpdateTargetSummary {
  target: "web" | "mobile" | "desktop" | string;
  version: string;
  host_release?: string | null;
  build?: string | null;
  current_build?: string | null;
  file: string;
  size_bytes: number;
  download_bytes: number;
  requires_restart: boolean;
  can_install: boolean;
  has_delta?: boolean;
}

export interface HostUpdateAvailable {
  version: string;
  tag: string;
  can_install: boolean;
  mode: string;
  requires_restart: boolean;
}

export interface UpdateStatusResponse {
  ok: boolean;
  status: string;
  error?: string | null;
  release_version: string;
  core_version: string;
  web_build?: string | null;
  mobile_build?: string | null;
  checked_at?: string | null;
  latest_version?: string | null;
  latest_tag?: string | null;
  available: UpdateTargetSummary[];
  host_update_available?: HostUpdateAvailable | null;
  capabilities: UpdateCapabilities;
  last_installed_build?: string | null;
  last_installed_component?: string | null;
}

export interface UpdateInstallResponse {
  ok: boolean;
  target: string;
  status: string;
  build?: string;
  release_version?: string;
  requires_restart: boolean;
}

export interface CaptureStatusSnapshot {
  capture_host_connected?: boolean;
  capturing: boolean;
  paused_intake: boolean;
  pending_upload: number;
  pending_asr: number;
  updated_at: string;
}

export interface AsrDelegateConfig {
  target_member_id?: string | null;
  fallback_local: boolean;
  asr_disabled: boolean;
}

export interface CenterMemberRecord {
  member_id: string;
  instance_id: string;
  display_name: string;
  pub_key: string;
  status: "active" | "removed" | "auth_revoked" | string;
  addresses: string[];
  rejected_addresses: string[];
  active_address?: string | null;
  address_version: number;
  member_version: number;
  protocol_version: number;
  remote_state_seq: number;
  remote_state_summary: string;
  acked_state_seq: number;
  last_seen_at?: string | null;
  last_exchange_at?: string | null;
  last_error?: string | null;
  consecutive_failures: number;
  joined_at: string;
  removed_at?: string | null;
  capture_status?: CaptureStatusSnapshot | null;
}

export interface CenterInviteRecord {
  id: string;
  group_id: string;
  issuer_instance_id: string;
  display_name: string;
  expires_at: string;
  created_at: string;
  claimed_at?: string | null;
  cancelled_at?: string | null;
  status: "active" | "claimed" | "cancelled" | "expired" | string;
}

export interface CenterGroupStatus {
  ok: boolean;
  protocol_version: number;
  stage: string;
  capabilities?: string[];
  joined: boolean;
  detached_backup_copy: boolean;
  group_id?: string | null;
  local_member_id?: string | null;
  local_state_seq: number;
  local_instance_id: string;
  local_display_name: string;
  reachable_addresses: string[];
  desktop_host_managed: boolean;
  desktop_setup_completed?: boolean;
  lan_access_enabled: boolean;
  pending_sync_count?: number;
  config_backups?: string[];
  remote_media_count?: number;
  share_llm_credentials?: boolean;
  llm_explicitly_disabled?: boolean;
  allow_remote_capture_control?: boolean;
  asr_delegate?: AsrDelegateConfig;
  members: CenterMemberRecord[];
  invites: CenterInviteRecord[];
}

export interface GroupAgentAttachment {
  attachment_id: string;
  agent_id: string;
  member_id: string;
  instance_id: string;
  center_name: string;
  is_local: boolean;
  member_online: boolean;
  local_token_id: number | null;
  token_name: string;
  client: string;
  via: string;
  status: "active" | "revoked" | string;
  applied_status: "active" | "revoked" | string;
  applied_policy_version: number;
  sync_pending: boolean;
  can_rotate_local: boolean;
  last_seen_at?: string | null;
  updated_at: string;
}

export interface GroupAgentRecord {
  agent_id: string;
  name: string;
  display_name: string;
  description: string;
  client: string;
  scopes: string[];
  allowed_sources?: string[] | null;
  sync_policy?: TokenSyncPolicy | null;
  status: "active" | "paused" | "revoked" | string;
  policy_version: number;
  updated_at: string;
  updated_by_member_id: string;
  attachments: GroupAgentAttachment[];
}

export interface GroupAgentsResponse {
  ok: boolean;
  joined: boolean;
  local_member_id?: string;
  local_display_name?: string;
  agents: GroupAgentRecord[];
}

export interface CenterInviteCreateResult {
  id: string;
  url: string;
  group_id: string;
  issuer_instance_id: string;
  issuer_pub_key: string;
  display_name: string;
  expires_at: string;
  created_at: string;
  ttl_secs: number;
}

export interface CenterInvitePreview {
  valid: boolean;
  base_url: string;
  invite_id: string;
  group_id: string;
  issuer_instance_id: string;
  display_name: string;
  expires_at: string;
  protocol_version: number;
  sync_scope: string;
}

export interface ParsedCenterInvite {
  baseUrl: string;
  inviteId: string;
  secret: string;
  issuerPubKey: string;
}
