/**
 * Per-window ownership of backend update-stream subscriptions.
 *
 * A renderer window (its webContents) owns the subscriptions it made; nothing
 * else can release them. A backend stream forwarder runs only while at least
 * one window holds a subscription to it and the backend is running. When a
 * window's webContents is destroyed or its renderer process is gone, exactly
 * that window's subscriptions are released, so a reopened window starts from
 * zero.
 *
 * Within a window, the subscriptions belong to the page (document) that made
 * them. Every subscribe and unsubscribe carries the page identity preload
 * generated when the document loaded. When a full-page navigation commits
 * (Electron's `did-navigate`: main frame, cross-document; a reload is one),
 * the previous page is retired and its subscriptions are released, so the new
 * page starts from zero and a page that never subscribes leaves the streams
 * stopped. Same-document navigations (`did-navigate-in-page`) keep the page
 * and its counts. A message from a retired page is refused with its reason and
 * cannot release the current page's subscriptions.
 *
 * Ordering (observed on Electron 45 across `webContents.reload()`,
 * `location.reload()`, `reloadIgnoringCache()` and `loadFile()`): `did-navigate`
 * reaches main before any IPC from the new document, including an invoke made
 * while its preload is evaluated, and any IPC the old document sends while it
 * unloads reaches main before `did-navigate`. Releasing on `did-navigate`
 * therefore never releases a subscription of the page it committed. If a page
 * the window has not seen subscribes without an observed commit, it is still
 * the newer page: the previous page is retired and released first.
 *
 * Transport loss never releases a subscription; only its window can. The rule:
 * - The stream ended or failed while the backend runs: every subscribed window
 *   gets `<stream>:error`, the loss is counted, and the forwarder stays
 *   running. The bridge reconnects it (resuming from its cursor where the
 *   stream has one).
 * - The backend exited: every running forwarder is stopped, every subscribed
 *   window gets `<stream>:error`, the loss is counted, and the stream waits for
 *   the backend. When a backend is ready again, each stream that still has
 *   subscribers starts afresh. If the backend never returns, the streams stay
 *   stopped with their counts held.
 */

export const UPDATE_STREAMS = [
  'model-library',
  'model-download',
  'runtime-profile',
  'serving-status',
  'status-telemetry',
  'connector',
  'remote-provider',
] as const;

export type UpdateStream = (typeof UPDATE_STREAMS)[number];

/** The renderer-update error contract (`UpdateStreamError`) bounds the message. */
const UPDATE_STREAM_ERROR_MESSAGE_LIMIT = 1024;

/**
 * Renderer-window events that end the current page's subscriptions: the window
 * closed, its renderer is gone, or a full-page navigation committed a new page.
 */
const RELEASE_EVENTS = ['destroyed', 'render-process-gone', 'did-navigate'] as const;

/** The page identity preload generates per document: 128 random bits as hex. */
const PAGE_IDENTITY = /^[0-9a-f]{32}$/;

/** The part of Electron's WebContents a subscription owner uses. */
export interface SubscriberContents {
  isDestroyed(): boolean;
  send(channel: string, payload: unknown): void;
  on(event: (typeof RELEASE_EVENTS)[number], listener: () => void): unknown;
  removeListener(event: (typeof RELEASE_EVENTS)[number], listener: () => void): unknown;
}

/** The backend side of every update stream. */
export interface StreamTransport {
  /** Whether a backend is running that can serve a stream now. */
  isAvailable(): boolean;
  /** Start forwarding one stream; throws with the reason when it cannot start. */
  start(
    stream: UpdateStream,
    onUpdate: (payload: unknown) => void,
    onLoss: (message: string) => void
  ): void;
  stop(stream: UpdateStream): void;
}

/**
 * `idle`: no subscribers, forwarder stopped.
 * `waiting-for-backend`: subscribers held, no backend to serve them yet.
 * `running`: subscribers held, forwarder started.
 */
export type StreamTransportState = 'idle' | 'waiting-for-backend' | 'running';

export interface StreamSubscriptionState {
  /** Subscriptions held across all windows. */
  subscriptions: number;
  /** Windows holding at least one subscription. */
  windows: number;
  transport: StreamTransportState;
  /** Transport losses reported to subscribers since this owner was created. */
  transportLosses: number;
}

/** A subscribe or unsubscribe the owner refused; `message` is the reason. */
export class StreamSubscriptionRefusedError extends Error {
  constructor(readonly stream: UpdateStream, reason: string) {
    super(reason);
    this.name = 'StreamSubscriptionRefusedError';
  }
}

export function isUpdateStream(value: unknown): value is UpdateStream {
  return typeof value === 'string' && (UPDATE_STREAMS as readonly string[]).includes(value);
}

function requirePageIdentity(stream: UpdateStream, page: unknown): asserts page is string {
  if (typeof page !== 'string' || !PAGE_IDENTITY.test(page)) {
    throw new StreamSubscriptionRefusedError(stream,
      `A ${stream} subscription request must carry the page identity preload generates (32 lowercase hexadecimal characters).`);
  }
}

interface WindowSubscriptions {
  counts: Map<UpdateStream, number>;
  release: () => void;
}

/** The page a window currently shows, and the pages it has retired. */
interface WindowPages {
  current: string | null;
  retired: Set<string>;
}

interface StreamRecord {
  transport: StreamTransportState;
  transportLosses: number;
  /** Identifies the current forwarder; callbacks of a stopped one are ignored. */
  generation: number;
}

function reasonOf(error: unknown): string {
  const message = (error as { message?: unknown } | null)?.message;
  return typeof message === 'string' && message.length > 0 ? message : 'no reason was given';
}

export class StreamSubscriptionOwner {
  private readonly windows = new Map<SubscriberContents, WindowSubscriptions>();
  private readonly pages = new WeakMap<SubscriberContents, WindowPages>();
  private readonly streams = new Map<UpdateStream, StreamRecord>(
    UPDATE_STREAMS.map((stream) => [stream, { transport: 'idle', transportLosses: 0, generation: 0 }])
  );

  constructor(
    private readonly transport: StreamTransport,
    private readonly log: { warn(message: string): void }
  ) {}

  /**
   * Count one subscription for page `page` of `contents`, starting the
   * forwarder if it is the first.
   */
  subscribe(stream: UpdateStream, contents: SubscriberContents, page: unknown): void {
    requirePageIdentity(stream, page);
    if (contents.isDestroyed()) {
      throw new StreamSubscriptionRefusedError(stream, `The window subscribing to ${stream} updates is closed.`);
    }
    const pages = this.pagesOf(contents);
    if (pages.retired.has(page)) {
      throw new StreamSubscriptionRefusedError(stream,
        `The page subscribing to ${stream} updates was replaced by a navigation.`);
    }
    if (pages.current !== page) {
      // A page this window has not seen is the newer one; the previous page is gone.
      this.release(contents);
      pages.current = page;
    }
    const holder = this.windowFor(contents);
    holder.counts.set(stream, (holder.counts.get(stream) ?? 0) + 1);
    try {
      this.ensureForwarding(stream);
    } catch (error) {
      this.decrement(contents, holder, stream);
      this.stopIfUnsubscribed(stream);
      throw new StreamSubscriptionRefusedError(stream, `${stream} updates could not start: ${reasonOf(error)}`);
    }
  }

  /**
   * Release one subscription page `page` of `contents` holds, stopping the
   * forwarder after the last.
   */
  unsubscribe(stream: UpdateStream, contents: SubscriberContents, page: unknown): void {
    requirePageIdentity(stream, page);
    if (this.pages.get(contents)?.retired.has(page)) {
      throw new StreamSubscriptionRefusedError(stream,
        `The page releasing a ${stream} subscription was replaced by a navigation; its subscriptions were already released.`);
    }
    const holder = this.windows.get(contents);
    if (!holder || this.pages.get(contents)?.current !== page || !holder.counts.get(stream)) {
      throw new StreamSubscriptionRefusedError(stream, `This window holds no ${stream} subscription to release.`);
    }
    this.decrement(contents, holder, stream);
    this.stopIfUnsubscribed(stream);
  }

  /**
   * Retire the page `contents` shows and release every subscription it holds
   * (the window closed, its renderer is gone, or a new page replaced it).
   */
  release(contents: SubscriberContents): void {
    const pages = this.pages.get(contents);
    if (pages?.current) {
      pages.retired.add(pages.current);
      pages.current = null;
    }
    const holder = this.windows.get(contents);
    if (!holder) return;
    this.windows.delete(contents);
    holder.release();
    for (const stream of holder.counts.keys()) this.stopIfUnsubscribed(stream);
  }

  /** A backend is ready: start every stream that has subscribers and no forwarder. */
  backendReady(): void {
    for (const stream of UPDATE_STREAMS) {
      if (this.subscriptions(stream) === 0) continue;
      try {
        this.ensureForwarding(stream);
      } catch (error) {
        const message = `${stream} updates could not restart: ${reasonOf(error)}`;
        this.log.warn(message);
        this.reportLoss(stream, message);
      }
    }
  }

  /** The backend exited: stop every forwarder and tell its subscribers. */
  backendExited(reason: string): void {
    for (const stream of UPDATE_STREAMS) {
      const record = this.record(stream);
      if (record.transport !== 'running') continue;
      record.generation += 1;
      record.transport = 'waiting-for-backend';
      this.transport.stop(stream);
      this.reportLoss(stream, `${stream} updates stopped: ${reason}`);
    }
  }

  state(stream: UpdateStream): StreamSubscriptionState {
    const record = this.record(stream);
    let windows = 0;
    for (const holder of this.windows.values()) if (holder.counts.get(stream)) windows += 1;
    return {
      subscriptions: this.subscriptions(stream),
      windows,
      transport: record.transport,
      transportLosses: record.transportLosses,
    };
  }

  /** Subscriptions `contents` holds to `stream`. */
  windowSubscriptions(stream: UpdateStream, contents: SubscriberContents): number {
    return this.windows.get(contents)?.counts.get(stream) ?? 0;
  }

  private record(stream: UpdateStream): StreamRecord {
    return this.streams.get(stream)!;
  }

  private subscriptions(stream: UpdateStream): number {
    let total = 0;
    for (const holder of this.windows.values()) total += holder.counts.get(stream) ?? 0;
    return total;
  }

  private pagesOf(contents: SubscriberContents): WindowPages {
    let pages = this.pages.get(contents);
    if (!pages) {
      pages = { current: null, retired: new Set() };
      this.pages.set(contents, pages);
    }
    return pages;
  }

  private windowFor(contents: SubscriberContents): WindowSubscriptions {
    const existing = this.windows.get(contents);
    if (existing) return existing;
    // A closed window has no further pages to tell apart; any other release
    // retires the page so its late messages are refused as replaced.
    const listeners = RELEASE_EVENTS.map((event) => [event, event === 'destroyed'
      ? () => { this.release(contents); this.pages.delete(contents); }
      : () => this.release(contents)] as const);
    for (const [event, listener] of listeners) contents.on(event, listener);
    const holder: WindowSubscriptions = {
      counts: new Map(),
      release: () => {
        for (const [event, listener] of listeners) contents.removeListener(event, listener);
      },
    };
    this.windows.set(contents, holder);
    return holder;
  }

  private decrement(contents: SubscriberContents, holder: WindowSubscriptions, stream: UpdateStream): void {
    const remaining = (holder.counts.get(stream) ?? 0) - 1;
    if (remaining > 0) holder.counts.set(stream, remaining);
    else holder.counts.delete(stream);
    if (holder.counts.size === 0) {
      this.windows.delete(contents);
      holder.release();
    }
  }

  private ensureForwarding(stream: UpdateStream): void {
    const record = this.record(stream);
    if (record.transport === 'running') return;
    if (!this.transport.isAvailable()) {
      record.transport = 'waiting-for-backend';
      return;
    }
    const generation = record.generation + 1;
    record.generation = generation;
    const current = () => record.generation === generation && record.transport === 'running';
    // Mark running first: a start that reports synchronously must reach subscribers.
    record.transport = 'running';
    try {
      this.transport.start(
        stream,
        (payload) => { if (current()) this.send(stream, `${stream}:update`, payload); },
        (message) => { if (current()) this.reportLoss(stream, message); }
      );
    } catch (error) {
      record.generation += 1;
      record.transport = 'waiting-for-backend';
      throw error;
    }
  }

  private stopIfUnsubscribed(stream: UpdateStream): void {
    if (this.subscriptions(stream) > 0) return;
    const record = this.record(stream);
    const wasRunning = record.transport === 'running';
    record.generation += 1;
    record.transport = 'idle';
    if (wasRunning) this.transport.stop(stream);
  }

  private reportLoss(stream: UpdateStream, message: string): void {
    this.record(stream).transportLosses += 1;
    const bounded = (message.length > 0 ? message : `${stream} updates were lost`)
      .slice(0, UPDATE_STREAM_ERROR_MESSAGE_LIMIT);
    this.send(stream, `${stream}:error`, { message: bounded });
  }

  private send(stream: UpdateStream, channel: string, payload: unknown): void {
    for (const [contents, holder] of this.windows) {
      if (holder.counts.get(stream) && !contents.isDestroyed()) contents.send(channel, payload);
    }
  }
}
