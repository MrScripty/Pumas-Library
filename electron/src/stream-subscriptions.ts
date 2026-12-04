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
] as const;

export type UpdateStream = (typeof UPDATE_STREAMS)[number];

/** The renderer-update error contract (`UpdateStreamError`) bounds the message. */
const UPDATE_STREAM_ERROR_MESSAGE_LIMIT = 1024;

/** Renderer-window lifecycle events that end the window's subscriptions. */
const RELEASE_EVENTS = ['destroyed', 'render-process-gone'] as const;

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

interface WindowSubscriptions {
  counts: Map<UpdateStream, number>;
  release: () => void;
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
  private readonly streams = new Map<UpdateStream, StreamRecord>(
    UPDATE_STREAMS.map((stream) => [stream, { transport: 'idle', transportLosses: 0, generation: 0 }])
  );

  constructor(
    private readonly transport: StreamTransport,
    private readonly log: { warn(message: string): void }
  ) {}

  /** Count one subscription for `contents`, starting the forwarder if it is the first. */
  subscribe(stream: UpdateStream, contents: SubscriberContents): void {
    if (contents.isDestroyed()) {
      throw new StreamSubscriptionRefusedError(stream, `The window subscribing to ${stream} updates is closed.`);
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

  /** Release one subscription `contents` holds, stopping the forwarder after the last. */
  unsubscribe(stream: UpdateStream, contents: SubscriberContents): void {
    const holder = this.windows.get(contents);
    if (!holder || !holder.counts.get(stream)) {
      throw new StreamSubscriptionRefusedError(stream, `This window holds no ${stream} subscription to release.`);
    }
    this.decrement(contents, holder, stream);
    this.stopIfUnsubscribed(stream);
  }

  /** Release every subscription `contents` holds (its window or renderer is gone). */
  release(contents: SubscriberContents): void {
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

  private windowFor(contents: SubscriberContents): WindowSubscriptions {
    const existing = this.windows.get(contents);
    if (existing) return existing;
    const onGone = () => this.release(contents);
    for (const event of RELEASE_EVENTS) contents.on(event, onGone);
    const holder: WindowSubscriptions = {
      counts: new Map(),
      release: () => {
        for (const event of RELEASE_EVENTS) contents.removeListener(event, onGone);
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
