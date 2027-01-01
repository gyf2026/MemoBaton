export const DEFAULT_CREDENTIAL_KEY = "memobaton-admin-token";
const LEGACY_CREDENTIAL_KEY = "memophin-admin-token";
const DEFAULT_CREDENTIAL_PREFIX = "memobaton-admin-token:";
const LEGACY_CREDENTIAL_PREFIX = "memophin-admin-token:";
const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]", "::1"]);

export interface CredentialSetOptions {
  remember?: boolean;
}

export interface CredentialStore {
  get(targetId: string): string;
  set(targetId: string, token: string, options?: CredentialSetOptions): void;
  clear(targetId: string): void;
}

export class MemoryCredentialStore implements CredentialStore {
  private readonly tokens = new Map<string, string>();

  constructor(initial?: Record<string, string>) {
    if (initial) {
      for (const [key, value] of Object.entries(initial)) {
        const trimmed = value.trim();
        if (trimmed) this.tokens.set(key, trimmed);
      }
    }
  }

  get(targetId: string): string {
    return this.tokens.get(targetId) ?? "";
  }

  set(targetId: string, token: string): void {
    const trimmed = token.trim();
    if (!trimmed) {
      this.tokens.delete(targetId);
      return;
    }
    this.tokens.set(targetId, trimmed);
  }

  clear(targetId: string): void {
    this.tokens.delete(targetId);
  }
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface BrowserStorageCredentialStoreOptions {
  legacyKey?: string;
  defaultTargetId?: string;
  keyPrefix?: string;
  session?: StorageLike | null;
  local?: StorageLike | null;
}

function getSafeStorage(kind: "sessionStorage" | "localStorage"): StorageLike | null {
  try {
    if (typeof globalThis === "undefined") return null;
    const candidate = (globalThis as Record<string, unknown>)[kind];
    if (
      candidate &&
      typeof candidate === "object" &&
      typeof (candidate as StorageLike).getItem === "function" &&
      typeof (candidate as StorageLike).setItem === "function" &&
      typeof (candidate as StorageLike).removeItem === "function"
    ) {
      return candidate as StorageLike;
    }
  } catch {
    // Ignore storage access errors (e.g. restricted sandbox)
  }
  return null;
}

/**
 * Target-scoped credential store backed by sessionStorage/localStorage.
 * Falls back to the legacy web-origin key only for the default target, and
 * reads legacy `memophin-admin-token` keys when the new `memobaton-admin-token`
 * key is absent.
 */
export class BrowserStorageCredentialStore implements CredentialStore {
  private readonly legacyKey: string;
  private readonly defaultTargetId: string;
  private readonly keyPrefix: string;
  private readonly sessionOverride: StorageLike | null | undefined;
  private readonly localOverride: StorageLike | null | undefined;

  constructor(options: BrowserStorageCredentialStoreOptions = {}) {
    this.legacyKey = options.legacyKey ?? DEFAULT_CREDENTIAL_KEY;
    this.defaultTargetId = options.defaultTargetId ?? "default";
    this.keyPrefix = options.keyPrefix ?? DEFAULT_CREDENTIAL_PREFIX;
    this.sessionOverride = options.session;
    this.localOverride = options.local;
  }

  private session(): StorageLike | null {
    return this.sessionOverride === undefined ? getSafeStorage("sessionStorage") : this.sessionOverride;
  }

  private local(): StorageLike | null {
    return this.localOverride === undefined ? getSafeStorage("localStorage") : this.localOverride;
  }

  private scopedKey(targetId: string): string {
    return `${this.keyPrefix}${targetId}`;
  }

  private fallbackKey(targetId: string): string | null {
    if (this.isDefaultTarget(targetId)) {
      return this.legacyKey === DEFAULT_CREDENTIAL_KEY ? LEGACY_CREDENTIAL_KEY : null;
    }
    if (this.keyPrefix === DEFAULT_CREDENTIAL_PREFIX) {
      return `${LEGACY_CREDENTIAL_PREFIX}${targetId}`;
    }
    return null;
  }

  private isDefaultTarget(targetId: string): boolean {
    return (
      !targetId ||
      targetId === this.defaultTargetId ||
      targetId === this.legacyKey ||
      targetId === LEGACY_CREDENTIAL_KEY
    );
  }

  get(targetId: string): string {
    const key = this.isDefaultTarget(targetId) ? this.legacyKey : this.scopedKey(targetId);
    const read = (storage: StorageLike | null, k: string): string => {
      if (!storage) return "";
      try {
        return storage.getItem(k) || "";
      } catch {
        return "";
      }
    };

    const scopedSession = read(this.session(), key);
    if (scopedSession) return scopedSession;
    const scopedLocal = read(this.local(), key);
    if (scopedLocal) return scopedLocal;

    const fb = this.fallbackKey(targetId);
    if (fb && fb !== key) {
      const fbSession = read(this.session(), fb);
      if (fbSession) return fbSession;
      const fbLocal = read(this.local(), fb);
      if (fbLocal) return fbLocal;
    }

    return "";
  }

  set(targetId: string, token: string, options?: CredentialSetOptions): void {
    const trimmed = token.trim();
    if (!trimmed) {
      this.clear(targetId);
      return;
    }
    const key = this.isDefaultTarget(targetId) ? this.legacyKey : this.scopedKey(targetId);
    const remember = options?.remember === true;
    const session = this.session();
    const local = this.local();
    try {
      if (remember) {
        local?.setItem(key, trimmed);
        session?.removeItem(key);
      } else {
        session?.setItem(key, trimmed);
        local?.removeItem(key);
      }
    } catch {
      // Ignore storage quota/privacy errors
    }
  }

  clear(targetId: string): void {
    const key = this.isDefaultTarget(targetId) ? this.legacyKey : this.scopedKey(targetId);
    const fb = this.fallbackKey(targetId);
    const keys = fb && fb !== key ? [key, fb] : [key];
    const session = this.session();
    const local = this.local();
    for (const k of keys) {
      try {
        session?.removeItem(k);
      } catch {
        // Ignore
      }
      try {
        local?.removeItem(k);
      } catch {
        // Ignore
      }
    }
  }
}

export interface RequestAdapterInput {
  method: string;
  path: string;
  headers?: Record<string, string>;
  body?: BodyInit | Uint8Array | ArrayBuffer | Blob | string | null;
  signal?: AbortSignal;
  credentials?: RequestCredentials;
  baseUrl?: string;
}

export interface RequestAdapterResponse {
  ok: boolean;
  status: number;
  headers: Headers;
  json(): Promise<unknown>;
  text(): Promise<string>;
  blob(): Promise<Blob>;
  body: ReadableStream<Uint8Array> | null;
}

export interface RequestAdapter {
  request(input: RequestAdapterInput): Promise<RequestAdapterResponse>;
}

export function normalizeBaseUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  return trimmed.replace(/\/+$/, "");
}

export function isLoopbackHostname(hostname: string): boolean {
  return LOOPBACK_HOSTS.has(hostname.trim().toLowerCase());
}

/** Service endpoints only. LAN HTTP is plaintext and requires a trusted network. */
export function backendAddressKind(raw: string): "loopback" | "lan-http" | "https" | null {
  if (!/^https?:\/\/[^/]/i.test(raw.trim()) || /[\\?#\x00-\x1f\x7f]/.test(raw)) return null;
  try {
    const url = new URL(raw);
    if (url.username || url.password || url.port === "0" || !/^https?:$/.test(url.protocol)) return null;
    const host = url.hostname;
    const ipv4 = /^\d+\.\d+\.\d+\.\d+$/.test(host);
    if (isLoopbackHostname(host) || (ipv4 && host.startsWith("127."))) return "loopback";
    if (url.protocol === "https:") return "https";
    // URL canonicalizes IP literals. Do not resolve names or trust private-looking prefixes.
    if (ipv4 && /^(?:10\.|192\.168\.|172\.(?:1[6-9]|2\d|3[01])\.)/.test(host)) return "lan-http";
    return /^\[f[cd][0-9a-f]{2}:/.test(host) ? "lan-http" : null;
  } catch {
    return null;
  }
}

export function resolveRequestUrl(baseUrl: string, path: string): { url: string; parsed: URL | null } {
  const normalizedBase = normalizeBaseUrl(baseUrl);
  const isAbsolutePath = /^https?:\/\//i.test(path);
  const candidate = isAbsolutePath
    ? path
    : normalizedBase
      ? `${normalizedBase}${path.startsWith("/") ? path : `/${path}`}`
      : path;

  try {
    if (normalizedBase) {
      return { url: candidate, parsed: new URL(candidate, normalizedBase) };
    }
    if (typeof window !== "undefined" && window.location?.origin) {
      return { url: candidate, parsed: new URL(candidate, window.location.origin) };
    }
    if (isAbsolutePath) {
      return { url: candidate, parsed: new URL(candidate) };
    }
    return { url: candidate, parsed: null };
  } catch {
    return { url: candidate, parsed: null };
  }
}

/**
 * Ensures requests cannot escape the configured target origin.
 * Relative paths are allowed when baseUrl is empty (same-origin web mode).
 */
export function isAllowedTargetOrigin(baseUrl: string, requestUrl: string): boolean {
  const normalizedBase = normalizeBaseUrl(baseUrl);
  if (!normalizedBase) {
    if (typeof window !== "undefined" && window.location?.protocol === "http:" && !backendAddressKind(window.location.origin)) return false;
    if (/^[a-z][a-z0-9+.-]*:/i.test(requestUrl) || requestUrl.startsWith("//")) {
      if (typeof window !== "undefined" && window.location?.origin) {
        try {
          return new URL(requestUrl, window.location.origin).origin === window.location.origin;
        } catch {
          return false;
        }
      }
      return false;
    }
    return true;
  }

  try {
    if (!backendAddressKind(normalizedBase)) return false;
    const baseOrigin = new URL(normalizedBase).origin;
    const targetOrigin = new URL(requestUrl, normalizedBase).origin;
    return baseOrigin === targetOrigin;
  } catch {
    return false;
  }
}

export interface FetchRequestAdapterOptions {
  baseUrl?: string;
  credentials?: RequestCredentials;
  fetchImpl?: typeof fetch;
  restrictTargetOrigin?: boolean;
}

export class FetchRequestAdapter implements RequestAdapter {
  private baseUrl: string;
  private readonly defaultCredentials: RequestCredentials;
  private readonly fetchImpl: typeof fetch;
  private readonly restrictTargetOrigin: boolean;

  constructor(options: FetchRequestAdapterOptions = {}) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl ?? "");
    this.defaultCredentials = options.credentials ?? "same-origin";
    this.fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis);
    this.restrictTargetOrigin = options.restrictTargetOrigin ?? true;
  }

  getBaseUrl(): string {
    return this.baseUrl;
  }

  setBaseUrl(nextBaseUrl: string): void {
    this.baseUrl = normalizeBaseUrl(nextBaseUrl);
  }

  async request(input: RequestAdapterInput): Promise<RequestAdapterResponse> {
    const effectiveBase = input.baseUrl !== undefined ? normalizeBaseUrl(input.baseUrl) : this.baseUrl;
    const { url } = resolveRequestUrl(effectiveBase, input.path);

    if (this.restrictTargetOrigin && !isAllowedTargetOrigin(effectiveBase, url)) {
      throw new Error("Request URL blocked: origin does not match target or transport is insecure");
    }

    const body =
      input.body === null || input.body === undefined
        ? undefined
        : (input.body as BodyInit);

    const resp = await this.fetchImpl(url, {
      redirect: "error",
      method: input.method,
      headers: input.headers,
      body,
      signal: input.signal,
      credentials: input.credentials ?? this.defaultCredentials,
    });

    return {
      ok: resp.ok,
      status: resp.status,
      headers: resp.headers,
      json: () => resp.json(),
      text: () => resp.text(),
      blob: () => resp.blob(),
      body: resp.body,
    };
  }
}

export interface RequestGuardToken {
  readonly generation: number;
  readonly signal: AbortSignal;
  isCurrent(): boolean;
}

/**
 * Tracks request generation and aborts superseded in-flight requests so late
 * responses from previous targets or filters are cleanly discarded.
 */
export class RequestGuard {
  private gen = 0;
  private controller: AbortController | null = null;

  next(externalSignal?: AbortSignal): RequestGuardToken {
    this.gen += 1;
    const myGen = this.gen;
    this.controller?.abort();
    const myController = new AbortController();
    this.controller = myController;

    if (externalSignal) {
      if (externalSignal.aborted) {
        myController.abort(externalSignal.reason);
      } else {
        externalSignal.addEventListener(
          "abort",
          () => {
            myController.abort(externalSignal.reason);
          },
          { once: true },
        );
      }
    }

    return {
      generation: myGen,
      signal: myController.signal,
      isCurrent: () => myGen === this.gen && !myController.signal.aborted,
    };
  }

  abort(): void {
    this.gen += 1;
    this.controller?.abort();
    this.controller = null;
  }

  get currentGeneration(): number {
    return this.gen;
  }
}

export function makeRequestGuard(): {
  next(externalSignal?: AbortSignal): { signal: AbortSignal; isCurrent: () => boolean };
  abort(): void;
} {
  const guard = new RequestGuard();
  return {
    next(externalSignal?: AbortSignal) {
      const token = guard.next(externalSignal);
      return {
        signal: token.signal,
        isCurrent: token.isCurrent,
      };
    },
    abort() {
      guard.abort();
    },
  };
}

/**
 * Cache partitioned by (targetId, principalKey) so switching backends or
 * credentials never leaks stale entries across targets or principals.
 */
export class TargetScopedCache<K, V> {
  private readonly buckets = new Map<string, Map<K, V>>();

  private bucketKey(targetId: string, principalKey: string): string {
    return `${encodeURIComponent(targetId)}::${encodeURIComponent(principalKey)}`;
  }

  get(targetId: string, principalKey: string, key: K): V | undefined {
    return this.buckets.get(this.bucketKey(targetId, principalKey))?.get(key);
  }

  has(targetId: string, principalKey: string, key: K): boolean {
    return this.buckets.get(this.bucketKey(targetId, principalKey))?.has(key) ?? false;
  }

  set(targetId: string, principalKey: string, key: K, value: V): void {
    const bk = this.bucketKey(targetId, principalKey);
    let bucket = this.buckets.get(bk);
    if (!bucket) {
      bucket = new Map<K, V>();
      this.buckets.set(bk, bucket);
    }
    bucket.set(key, value);
  }

  delete(targetId: string, principalKey: string, key: K): boolean {
    return this.buckets.get(this.bucketKey(targetId, principalKey))?.delete(key) ?? false;
  }

  clearTarget(targetId: string): void {
    const prefix = `${encodeURIComponent(targetId)}::`;
    for (const bk of Array.from(this.buckets.keys())) {
      if (bk.startsWith(prefix)) {
        this.buckets.delete(bk);
      }
    }
  }

  clearPrincipal(targetId: string, principalKey: string): void {
    this.buckets.delete(this.bucketKey(targetId, principalKey));
  }

  clearAll(): void {
    this.buckets.clear();
  }

  sizeFor(targetId: string, principalKey: string): number {
    return this.buckets.get(this.bucketKey(targetId, principalKey))?.size ?? 0;
  }
}
