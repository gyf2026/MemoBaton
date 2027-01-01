// One store per authenticated view. Only explicitly selected JSON reads enter it.
export type Snapshot<T> = { data?: T; error?: unknown; pending: boolean; at?: number };
type Loader<T> = (signal: AbortSignal, previous?: T) => Promise<T>;
type Entry<T> = {
  value: Snapshot<T>;
  controller?: AbortController;
  previous?: T;
  readers: Map<() => void, Loader<T>>;
};
const empty = { pending: true };
export class Snapshots {
  private entries = new Map<string, Entry<unknown>>();
  private paused = false;
  private held = false;
  private readonly now: () => number;
  constructor(now = () => performance.now()) {
    this.now = now;
  }
  private retired = false;
  private entry<T>(key: string): Entry<T> {
    let entry = this.entries.get(key);
    if (!entry) {
      // Bound inactive filter/recorder variants without evicting live readers.
      if (this.entries.size >= 64) {
        for (const [old, candidate] of this.entries) {
          if (candidate.readers.size) continue;
          this.entries.delete(old);
          break;
        }
      }
      entry = { value: empty, readers: new Map() };
      this.entries.set(key, entry);
    }
    return entry as Entry<T>;
  }
  get<T>(key: string): Snapshot<T> {
    return (this.entries.get(key)?.value ?? empty) as Snapshot<T>;
  }
  // A connection bootstrap may already have fetched this view's metadata.
  seed<T>(key: string, data: T, at: number) {
    if (!this.retired && !this.entries.has(key)) this.entry<T>(key).value = { data, at, pending: false };
  }
  // Keep the first read alive across rapid tab changes. Release the temporary
  // subscription on settlement so writes do not reload unvisited tabs.
  prefetch<T>(key: string, load: Loader<T>) {
    const entry = this.entries.get(key);
    if (this.retired || this.held || (entry && !entry.controller)) return;
    const detach = this.subscribe(key, () => {
      if (!this.get(key).pending) detach();
    }, load);
  }
  subscribe<T>(key: string, notify: () => void, load: Loader<T>) {
    if (this.retired) return () => {};
    const entry = this.entry<T>(key);
    entry.readers.set(notify, load);
    this.read(key);
    return () => {
      entry.readers.delete(notify);
      if (entry.readers.size) return;
      entry.controller?.abort();
      entry.controller = undefined;
      if (entry.value.at == null) this.entries.delete(key);
      else entry.value = { ...entry.value, pending: false };
    };
  }
  read<T>(key: string, force = false, append?: Loader<T>) {
    const entry = this.entries.get(key) as Entry<T> | undefined;
    if (!entry || this.retired || !entry.readers.size) return;
    const previous = entry.value;
    const fresh = previous.at != null && this.now() - previous.at < 10000;
    if (!force && (entry.controller || fresh)) return;
    // A write invalidates and starts a fresh read before the editor calls reload.
    if (force && entry.controller && previous.at == null && !append) return;
    if (this.paused || this.held) {
      if (force) entry.value = { ...previous, at: undefined };
      return;
    }
    entry.controller?.abort();
    const ctl = (entry.controller = new AbortController());
    const load = append ?? entry.readers.values().next().value!;
    const publish = (value: Snapshot<T>) => {
      entry.value = value;
      for (const listener of entry.readers.keys()) listener();
    };
    publish({ ...previous, pending: true, error: undefined });
    load(ctl.signal, previous.data ?? entry.previous).then(
      (data) => {
        if (ctl.signal.aborted) return;
        entry.controller = undefined;
        entry.previous = undefined;
        publish({ data, pending: false, at: append ? previous.at : this.now() });
      },
      (error) => {
        if (ctl.signal.aborted) return;
        entry.controller = undefined;
        entry.previous = undefined;
        publish({ error, pending: false });
      },
    );
  }
  // The SDK already shields the whole view and validates a sensitive 403.
  // Drop reusable results, but do not replay the denied operation in a loop.
  hold(held: boolean) {
    this.held = held;
    if (held) this.discardInactive();
  }
  private discardInactive() {
    for (const [key, entry] of this.entries) {
      entry.previous = undefined;
      if (!entry.readers.size) this.entries.delete(key);
      else entry.value = { ...entry.value, at: undefined };
    }
  }
  pause() {
    this.paused = true;
    for (const entry of this.entries.values()) {
      if (entry.controller) {
        entry.controller.abort();
        entry.controller = undefined;
        entry.value = { ...entry.value, at: undefined };
      }
    }
  }
  // An offline permission probe must not make a dormant view reusable.
  offline() {
    this.pause();
    this.discardInactive();
  }
  resume(reconnect = false) {
    if (!this.paused && !reconnect) return;
    this.paused = false;
    for (const key of this.entries.keys()) this.read(key);
  }
  invalidate(clear = false) {
    for (const [key, entry] of this.entries) {
      entry.controller?.abort();
      entry.controller = undefined;
      if (clear) {
        entry.previous = undefined;
        entry.value = empty;
      } else if (!entry.readers.size) {
        // A write may have deleted a row. Keep the loaded depth for the
        // next loader, but never present the pre-write prefix as a cache hit.
        entry.previous = entry.value.data ?? entry.previous;
        entry.value = empty;
      } else entry.value = { ...entry.value, at: undefined };
      if (entry.readers.size) {
        for (const listener of entry.readers.keys()) listener();
        this.read(key);
      } else if (clear) this.entries.delete(key);
    }
  }
  close() {
    this.retired = true;
    this.invalidate(true);
    this.entries.clear();
  }
}
