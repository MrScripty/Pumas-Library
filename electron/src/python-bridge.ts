/**
 * Backend Sidecar Bridge
 *
 * Manages the Rust backend process (pumas-rpc) and provides RPC communication.
 * Handles process lifecycle, health checks, and automatic restarts.
 */

import { spawn, ChildProcess } from 'child_process';
import * as fs from 'fs';
import * as http from 'http';
import { randomBytes } from 'crypto';
import log from 'electron-log';
import { BackendStartupError, BackendStartupFailureReader } from './backend-startup';
import { decodeS3ImportRpcResult, isS3ImportMethod, S3_RPC_FAILURE, S3_RPC_RESPONSE_LIMIT } from './s3-import-rpc';
import { requestSecrets } from './s3-sources-contract';

type BridgeTimer = ReturnType<typeof setTimeout>;

export interface PythonBridgeTimerController {
  setTimeout(callback: () => void, delayMs: number): BridgeTimer;
  clearTimeout(timer: BridgeTimer): void;
}

const NODE_TIMER_CONTROLLER: PythonBridgeTimerController = {
  setTimeout: (callback, delayMs) => setTimeout(callback, delayMs),
  clearTimeout: (timer) => clearTimeout(timer),
};

export interface PythonBridgeOptions {
  /** Port for the RPC server (0 = auto-assign) */
  port: number;
  /** Enable debug mode */
  debug: boolean;
  /** Restart on crash */
  autoRestart?: boolean;
  /** Maximum restart attempts */
  maxRestarts?: number;
  /** Path to pumas-rpc binary */
  rustBinaryPath: string;
  /** Launcher root directory */
  launcherRoot: string;
  /** Library volume to open by itself, in place of the launcher root's library. */
  libraryVolume?: string;
  /** Startup cancellation, shutdown RPC and natural-exit grace, including HTTP/core drain (default: 30 seconds). */
  shutdownGraceMs?: number;
  /** Time to observe exit after forced termination (default: 5 seconds). */
  shutdownForceWaitMs?: number;
  /** Timer controller for lifecycle testing */
  timerController?: PythonBridgeTimerController;
  /** Called each time a backend process becomes ready, including after a crash restart. */
  onReady?: () => void;
  /** Called when the live backend process exits, with a bounded description. */
  onExit?: (reason: string) => void;
}

interface RPCError {
  code: number;
  message: string;
  data?: unknown;
}

interface RPCResponse {
  result?: unknown;
  error?: RPCError | string;
}

/**
 * A starting backend must announce readiness and answer its health check
 * within this long, or startup fails with a typed reason.
 */
export const BACKEND_READINESS_TIMEOUT_MS = 30_000;
/**
 * The same for a backend that opens a library volume by itself: it looks the
 * whole drive through first, for up to 60 seconds, and waits up to 15 for
 * another Pumas (`OPEN_LIMIT` and `PATIENCE` in the backend's `alone.rs`).
 */
export const LIBRARY_VOLUME_READINESS_TIMEOUT_MS = BACKEND_READINESS_TIMEOUT_MS + 90_000;
export const SHUTDOWN_GRACE_MS = 30_000;
export const SHUTDOWN_FORCE_WAIT_MS = 5_000;
/**
 * How long a start takes at most until it is ready or has failed. One with a
 * library volume may stop, and start again with the selected library.
 */
export function startupLimitMs(libraryVolume: string | null): number {
  return libraryVolume === null ? BACKEND_READINESS_TIMEOUT_MS
    : LIBRARY_VOLUME_READINESS_TIMEOUT_MS + SHUTDOWN_GRACE_MS + SHUTDOWN_FORCE_WAIT_MS
      + BACKEND_READINESS_TIMEOUT_MS;
}
/** Health checks run this long after the previous one settles. */
export const HEALTH_CHECK_INTERVAL_MS = 30_000;
/**
 * A ready backend that fails this many consecutive health checks is treated as
 * hung and restarted through the normal crash-recovery chain. Each check can
 * take up to its RPC deadline, so this is minutes of unresponsiveness, not a
 * transient stall.
 */
export const HEALTH_FAILURES_BEFORE_RESTART = 3;

export function rpcRequestTimeoutMs(method: string): number | null {
  // A model may take as long to load as it needs. The backend follows the load
  // and ends it when its server falls silent, so no time is too long here; when
  // the backend goes, its socket closes.
  if (method === 'serve_model') return null;
  // It can stop a load, which waits until the server let go of the model. The
  // backend bounds each step.
  if (method === 'unserve_model') return null;
  // Managed Python may need a uv bootstrap, interpreter install, index scan,
  // and several wheel previews before the RPC returns any bytes. Allow these
  // operations 15 minutes while keeping a finite HTTP socket deadline.
  if (method === 'get_torch_runtime_options'
    || method === 'preview_torch_runtime') return 900_000;
  // These may first check that a selected Torch still imports. The backend
  // follows that import and gives up when it stops moving, so on a busy
  // computer it can be long; this deadline only bounds an abandoned call.
  if (method === 'trial_torch_runtime'
    || method === 'switch_version'
    || method === 'set_default_version'
    || method === 'remove_version'
    || method === 'launch_runtime_profile') return 900_000;
  // A typed model operation runs as long as its generation or transcription
  // does; the backend ends it when this socket closes, so the deadline only
  // bounds an abandoned call.
  if (method === 'run_model_operation') return 900_000;
  // A first version listing waits for GitHub. The backend gives up only when
  // GitHub stops sending, not after a fixed time, so a listing arriving on a
  // slow connection finishes; this deadline only bounds an abandoned call.
  if (method === 'get_available_versions') return 900_000;
  // Likewise a cloud provider's model list and price page.
  if (method === 'refresh_remote_catalog') return 900_000;
  // A backfill answers when every model is done, and fetches the images and
  // video of each card. The backend limits each model; this deadline only
  // bounds an abandoned call.
  if (method === 'backfill_library_companion_files'
    || method === 'backfill_model_companion_files') return 21_600_000;
  // The first question starts the installed runtime to read its recipes and
  // reads the header of every library file, which may be on drives that are
  // asleep. The backend bounds the runtime; this only bounds an abandoned call.
  if (method === 'get_model_parts') return 900_000;
  // A slow drive, and a database that must be copied before it is read: the
  // backend gives up after five minutes and says why.
  if (method === 'open_found_library_volume' || method === 'check_library_volume') return 330_000;
  // It reads drives that have just come back, which may be slow.
  if (method === 'check_unfinished_change') return 330_000;
  // The same look first, and then every model of the drive is added.
  if (method === 'register_library_volume') return 900_000;
  // It may wait for other work on the library, then read what a stopped move
  // copied back, and save and delete one model after the other. The reply says
  // where everything is; this deadline only bounds an abandoned call.
  if (method === 'forget_library_volume') return 900_000;
  return 60_000;
}

export type ModelLibraryUpdateListener = (payload: unknown) => void;
export type ModelDownloadUpdateListener = (payload: unknown) => void;
export type RuntimeProfileUpdateListener = (payload: unknown) => void;
export type ServingStatusUpdateListener = (payload: unknown) => void;
export type StatusTelemetryUpdateListener = (payload: unknown) => void;
export type ConnectorUpdateListener = (payload: unknown) => void;
export type RemoteProviderUpdateListener = (payload: unknown) => void;
export type StreamErrorListener = (message: string) => void;

export interface ParsedSseChunk {
  buffer: string;
  payloads: unknown[];
}

function parseNamedSseChunk(
  previousBuffer: string,
  chunk: string,
  expectedEventName: string,
  warningLabel: string
): ParsedSseChunk {
  const combined = previousBuffer + chunk;
  const blocks = combined.split(/\r?\n\r?\n/);
  const buffer = blocks.pop() ?? '';
  const payloads: unknown[] = [];

  for (const block of blocks) {
    let eventName = 'message';
    const dataLines: string[] = [];

    for (const line of block.split(/\r?\n/)) {
      if (line.startsWith('event:')) {
        eventName = line.slice('event:'.length).trim();
      } else if (line.startsWith('data:')) {
        const rawData = line.slice('data:'.length);
        dataLines.push(rawData.startsWith(' ') ? rawData.slice(1) : rawData);
      }
    }

    if (eventName !== expectedEventName || dataLines.length === 0) {
      continue;
    }

    try {
      payloads.push(JSON.parse(dataLines.join('\n')));
    } catch (error) {
      log.warn(`Ignoring invalid ${warningLabel} SSE payload`, error);
    }
  }

  return { buffer, payloads };
}

export function parseModelLibraryUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'model-library-update', 'model-library');
}

export function parseModelDownloadUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'model-download-update', 'model download');
}

export function parseRuntimeProfileUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'runtime-profile-update', 'runtime-profile');
}

export function parseServingStatusUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'serving-status-update', 'serving-status');
}

export function parseStatusTelemetryUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'status-telemetry-update', 'status telemetry');
}

export function parseConnectorUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'connector-update', 'connector');
}

export function parseRemoteProviderUpdateSseChunk(
  previousBuffer: string,
  chunk: string
): ParsedSseChunk {
  return parseNamedSseChunk(previousBuffer, chunk, 'remote-provider-update', 'remote-provider');
}

interface NamedSseStreamSpec {
  label: string;
  path: string;
  expectedEventName: string;
  warningLabel: string;
  supportsCursor: boolean;
}

interface NamedSseStreamRuntime {
  getPort(): number;
  isRunning(): boolean;
  isShuttingDown(): boolean;
}

class NamedSseStreamOwner {
  request: http.ClientRequest | null = null;
  buffer = '';
  cursor: string | null = null;
  listener: ((payload: unknown) => void) | null = null;
  errorListener: StreamErrorListener | null = null;
  reconnectTimer: BridgeTimer | null = null;

  constructor(
    private readonly spec: NamedSseStreamSpec,
    private readonly timerController: PythonBridgeTimerController,
    private readonly runtime: NamedSseStreamRuntime
  ) {}

  start(listener: (payload: unknown) => void, errorListener?: StreamErrorListener): void {
    this.listener = listener;
    this.errorListener = errorListener ?? null;
    this.cursor = null;
    if (!this.runtime.isRunning()) {
      throw new Error('Backend bridge not running');
    }
    this.open();
  }

  stop(): void {
    this.listener = null;
    this.errorListener = null;
    this.cursor = null;
    this.close();
    this.clearReconnectTimer();
  }

  resumeIfListening(): void {
    if (this.listener) {
      this.open();
    }
  }

  close(): void {
    if (this.request) {
      this.request.destroy();
      this.request = null;
    }
    this.buffer = '';
  }

  clearReconnectTimer(): void {
    if (this.reconnectTimer) {
      this.timerController.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  open(): void {
    if (!this.runtime.isRunning() || !this.listener) {
      return;
    }

    this.close();
    this.clearReconnectTimer();
    this.buffer = '';

    const cursorQuery = this.spec.supportsCursor && this.cursor
      ? `?cursor=${encodeURIComponent(this.cursor)}`
      : '';

    const req = http.get({
      hostname: '127.0.0.1',
      port: this.runtime.getPort(),
      path: `${this.spec.path}${cursorQuery}`,
      method: 'GET',
      // Each observation stream owns a single-request connection. Sharing a
      // pooled RPC connection would mix observation and operation custody.
      agent: false,
      headers: {
        Accept: 'text/event-stream',
      },
    }, (res) => {
      res.setEncoding('utf8');
      res.on('data', (chunk: string) => {
        const parsed = parseNamedSseChunk(
          this.buffer,
          chunk,
          this.spec.expectedEventName,
          this.spec.warningLabel
        );
        this.buffer = parsed.buffer;
        for (const payload of parsed.payloads) {
          if (
            this.spec.supportsCursor &&
            payload &&
            typeof payload === 'object' &&
            typeof (payload as { cursor?: unknown }).cursor === 'string'
          ) {
            this.cursor = (payload as { cursor: string }).cursor;
          }
          this.listener?.(payload);
        }
      });
      res.on('end', () => {
        this.request = null;
        this.buffer = '';
        if (!this.runtime.isShuttingDown()) {
          const message = `${this.spec.label} stream ended`;
          log.warn(message);
          this.errorListener?.(message);
          this.scheduleReconnect();
        }
      });
    });

    req.on('error', (error) => {
      this.request = null;
      this.buffer = '';
      if (!this.runtime.isShuttingDown()) {
        const message = `${this.spec.label} stream failed: ${error.message}`;
        log.warn(`${this.spec.label} stream failed:`, error);
        this.errorListener?.(message);
        this.scheduleReconnect();
      }
    });

    this.request = req;
  }

  scheduleReconnect(): void {
    if (
      this.runtime.isShuttingDown() ||
      !this.runtime.isRunning() ||
      !this.listener ||
      this.reconnectTimer
    ) {
      return;
    }

    this.reconnectTimer = this.timerController.setTimeout(() => {
      this.reconnectTimer = null;
      this.open();
    }, 1000);
  }
}

interface BackendExit {
  code: number | null;
  signal: NodeJS.Signals | null;
  startupError?: Error;
}

export const LAUNCH_NONCE_ENV = 'PUMAS_RPC_LAUNCH_NONCE';
const READY_PREFIX = 'PUMAS_RPC_READY=';

/**
 * Reads the backend's `PUMAS_RPC_READY={"version":1,"port":N,"nonce":...}`
 * stdout line. The port is accepted only from a line that echoes this
 * launch's nonce; a well-formed line naming another nonce is refused.
 */
export class BackendReadyReader {
  readonly port: Promise<number>;
  private buffered = '';
  private settled = false;
  private resolvePort!: (port: number) => void;
  private rejectPort!: (error: Error) => void;

  constructor(private readonly nonce: string) {
    this.port = new Promise<number>((resolve, reject) => {
      this.resolvePort = resolve;
      this.rejectPort = reject;
    });
  }

  push(chunk: string): void {
    if (this.settled) return;
    this.buffered += chunk;
    let newline = this.buffered.indexOf('\n');
    while (newline >= 0 && !this.settled) {
      const line = this.buffered.slice(0, newline).replace(/\r$/, '');
      this.buffered = this.buffered.slice(newline + 1);
      if (line.startsWith(READY_PREFIX)) this.readLine(line.slice(READY_PREFIX.length));
      newline = this.buffered.indexOf('\n');
    }
    // A line longer than any readiness frame is ordinary output; drop it.
    if (this.buffered.length > 4096) this.buffered = '';
  }

  private readLine(json: string): void {
    let frame: unknown;
    try {
      frame = JSON.parse(json);
    } catch {
      this.fail('the backend readiness line is not JSON');
      return;
    }
    if (typeof frame !== 'object' || frame === null || Array.isArray(frame)) {
      this.fail('the backend readiness line is not an object');
      return;
    }
    const { version, port, nonce } = frame as Record<string, unknown>;
    if (version !== 1) this.fail(`the backend readiness version ${JSON.stringify(version)} is not supported`);
    else if (!Number.isInteger(port) || (port as number) < 1 || (port as number) > 65_535) {
      this.fail('the backend readiness line names no valid port');
    } else if (nonce !== this.nonce) {
      this.fail('the backend readiness line does not echo this launch nonce');
    } else {
      this.settled = true;
      this.resolvePort(port as number);
    }
  }

  private fail(reason: string): void {
    this.settled = true;
    this.rejectPort(new Error(`Backend readiness refused: ${reason}`));
  }
}

export class PythonBridge {
  private options: Required<Omit<PythonBridgeOptions, 'timerController' | 'onReady' | 'onExit' | 'libraryVolume'>>
    & Pick<PythonBridgeOptions, 'libraryVolume'>;
  private timerController: PythonBridgeTimerController;
  private readonly lifecycleObserver: Pick<PythonBridgeOptions, 'onReady' | 'onExit'>;
  private process: ChildProcess | null = null;
  // Releasing the live slot does not discard the previous owner's cleanup receipt.
  private terminalExit: { child: ChildProcess; outcome: BackendExit } | null = null;
  private startPromise: Promise<void> | null = null;
  private failedStarts = new WeakMap<ChildProcess, Error>();
  private stopOperation: {
    child: ChildProcess | null;
    startup: Promise<void> | null;
    promise: Promise<void>;
    settled: boolean;
  } | null = null;
  private serverReady = false;
  private port = 0;
  /** Fresh per launch; the child echoes it so readiness is our own child's. */
  private launchNonce: string | null = null;
  private restartCount = 0;
  private isShuttingDown = false;
  private healthCheckTimer: BridgeTimer | null = null;
  private consecutiveHealthFailures = 0;
  private unresponsiveKillTimer: BridgeTimer | null = null;
  private restartTimer: BridgeTimer | null = null;
  private pendingRpcCalls = new Set<() => void>();
  private modelLibraryUpdateStream: NamedSseStreamOwner;
  private modelDownloadUpdateStream: NamedSseStreamOwner;
  private runtimeProfileUpdateStream: NamedSseStreamOwner;
  private servingStatusUpdateStream: NamedSseStreamOwner;
  private statusTelemetryUpdateStream: NamedSseStreamOwner;
  private connectorUpdateStream: NamedSseStreamOwner;
  private remoteProviderUpdateStream: NamedSseStreamOwner;

  constructor(options: PythonBridgeOptions) {
    const { timerController, onReady, onExit, ...runtimeOptions } = options;
    this.lifecycleObserver = { onReady, onExit };
    this.options = {
      autoRestart: true,
      maxRestarts: 3,
      shutdownGraceMs: SHUTDOWN_GRACE_MS,
      shutdownForceWaitMs: SHUTDOWN_FORCE_WAIT_MS,
      ...runtimeOptions,
    };
    for (const duration of [this.options.shutdownGraceMs, this.options.shutdownForceWaitMs]) {
      if (!Number.isSafeInteger(duration) || duration <= 0 || duration > 2_147_483_647) {
        throw new Error('Shutdown deadlines must be positive integer milliseconds within the timer range');
      }
    }
    this.timerController = timerController ?? NODE_TIMER_CONTROLLER;

    const streamRuntime: NamedSseStreamRuntime = {
      getPort: () => this.port,
      isRunning: () => this.process !== null,
      isShuttingDown: () => this.isShuttingDown,
    };
    this.modelLibraryUpdateStream = new NamedSseStreamOwner({
      label: 'Model-library update',
      path: '/events/model-library-updates',
      expectedEventName: 'model-library-update',
      warningLabel: 'model-library',
      supportsCursor: true,
    }, this.timerController, streamRuntime);
    this.modelDownloadUpdateStream = new NamedSseStreamOwner({
      label: 'Model download update',
      path: '/events/model-download-updates',
      expectedEventName: 'model-download-update',
      warningLabel: 'model download',
      supportsCursor: true,
    }, this.timerController, streamRuntime);
    this.runtimeProfileUpdateStream = new NamedSseStreamOwner({
      label: 'Runtime-profile update',
      path: '/events/runtime-profile-updates',
      expectedEventName: 'runtime-profile-update',
      warningLabel: 'runtime-profile',
      supportsCursor: false,
    }, this.timerController, streamRuntime);
    this.servingStatusUpdateStream = new NamedSseStreamOwner({
      label: 'Serving-status update',
      path: '/events/serving-status-updates',
      expectedEventName: 'serving-status-update',
      warningLabel: 'serving-status',
      supportsCursor: false,
    }, this.timerController, streamRuntime);
    this.statusTelemetryUpdateStream = new NamedSseStreamOwner({
      label: 'Status telemetry update',
      path: '/events/status-telemetry-updates',
      expectedEventName: 'status-telemetry-update',
      warningLabel: 'status telemetry',
      supportsCursor: true,
    }, this.timerController, streamRuntime);
    // Connector plugins (ADR 0017): each event is one connector's whole status.
    this.connectorUpdateStream = new NamedSseStreamOwner({
      label: 'Connector update',
      path: '/events/connector-updates',
      expectedEventName: 'connector-update',
      warningLabel: 'connector',
      supportsCursor: false,
    }, this.timerController, streamRuntime);
    // Cloud providers (ADR 0018): each event is every provider's state.
    this.remoteProviderUpdateStream = new NamedSseStreamOwner({
      label: 'Cloud provider update',
      path: '/events/remote-provider-updates',
      expectedEventName: 'remote-provider-update',
      warningLabel: 'remote-provider',
      supportsCursor: false,
    }, this.timerController, streamRuntime);

    log.info(`Backend bridge initialized: ${this.options.rustBinaryPath}`);
  }

  /**
   * Get the command and arguments for the backend
   */
  private getBackendCommand(launchNonce: string): { cmd: string; args: string[]; cwd: string; env: NodeJS.ProcessEnv } {
    return {
      cmd: this.options.rustBinaryPath,
      args: [
        // Port 0 lets the backend bind and report its own port, so no other
        // process can take a port Electron chose and released (ELE-06).
        '--port', String(this.options.port || 0),
        '--launcher-root', this.options.launcherRoot,
        ...(this.options.libraryVolume ? ['--library-volume', this.options.libraryVolume] : []),
        // stdin stays piped and is never written: when Electron dies the pipe
        // closes and the backend drains instead of orphaning (ELE-08).
        '--exit-on-stdin-eof',
        ...(this.options.debug ? ['--debug'] : []),
      ],
      cwd: this.options.launcherRoot,
      env: {
        ...process.env,
        RUST_LOG: this.options.debug ? 'debug' : 'info',
        // Environment, not argv: other local users can read argv.
        [LAUNCH_NONCE_ENV]: launchNonce,
      },
    };
  }

  /** The library volume a start opens by itself, or null. */
  getLibraryVolume(): string | null {
    return this.options.libraryVolume ?? null;
  }

  /** From the next start on, open the launcher root's own library. */
  openOwnLibrary(): void {
    this.options.libraryVolume = undefined;
    // A backend stuck on a drive that hangs was told to end, and does so once
    // the drive answers. It never came to the launcher root's library.
    if (this.stopOperation?.settled && this.process && this.process === this.stopOperation.child) {
      log.warn('The backend that opened a library volume has not ended yet');
      this.process = null;
    }
  }

  /**
   * Start the backend sidecar process
   */
  start(): Promise<void> {
    if ((this.stopOperation && !this.stopOperation.settled)
      || (this.isShuttingDown && (this.process || this.startPromise))) {
      return Promise.reject(new Error('Backend bridge stopping; previous cleanup may be unconfirmed'));
    }
    if (this.startPromise) return this.startPromise;
    if (this.process) {
      log.warn('Backend process already running');
      return Promise.resolve();
    }
    const starting = this.startProcess().finally(() => {
      if (this.startPromise === starting) this.startPromise = null;
    });
    this.startPromise = starting;
    return starting;
  }

  private async startProcess(): Promise<void> {
    this.isShuttingDown = false;
    this.serverReady = false;
    this.clearRestartTimer();
    this.clearHealthCheckTimer();

    // The backend reports its bound port in its readiness line.
    this.port = 0;
    const launchNonce = randomBytes(32).toString('hex');
    this.launchNonce = launchNonce;
    log.info('Starting backend bridge');

    // Get command configuration
    const { cmd, args, cwd, env } = this.getBackendCommand(launchNonce);

    // Verify binary exists
    if (!fs.existsSync(cmd)) {
      throw new Error(`Backend binary not found at ${cmd}. Run 'cargo build --release' in the rust/ directory.`);
    }

    // Ensure working directory exists
    if (!fs.existsSync(cwd)) {
      fs.mkdirSync(cwd, { recursive: true });
    }

    // Spawn process
    const child = spawn(cmd, args, {
      cwd,
      env,
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    this.process = child;
    this.stopOperation = null;
    // A parent that exits closes this pipe; nothing is ever written to it.
    child.stdin?.on('error', () => {});

    const backendLabel = 'Rust';
    const startupFailure = new BackendStartupFailureReader();
    const announcement = new BackendReadyReader(launchNonce);
    const announced = announcement.port;
    void announced.catch(() => {});
    // close follows stdout drain; exit can arrive before the diagnostic frame.
    let startupClosed!: () => void;
    const closedBeforeReady = new Promise<never>((_resolve, reject) => {
      startupClosed = () => reject(new BackendStartupError(startupFailure.reason, startupFailure.detail, startupFailure.staleInstance));
      child.once('close', startupClosed);
    });
    void closedBeforeReady.catch(() => {});

    // Sidecar output is backend diagnostics, not a user-facing record: it
    // stays at debug so the persisted (info) log never holds it. The startup
    // failure frame reaches the user through its own decoded channel.
    child.stdout?.on('data', (data: Buffer) => {
      if (!this.serverReady) {
        startupFailure.push(data.toString());
        announcement.push(data.toString());
      }
      // The readiness line carries the launch nonce; keep it out of logs.
      const output = data.toString().split('\n')
        .filter((line) => !line.startsWith(READY_PREFIX)).join('\n').trim();
      if (output) {
        log.debug(`[${backendLabel}] ${output}`);
      }
    });

    // Rust writes tracing logs to stderr.
    child.stderr?.on('data', (data: Buffer) => {
      const output = data.toString().trim();
      if (output) {
        log.debug(`[${backendLabel}] ${output}`);
      }
    });

    // Exit and failed-spawn close share one terminal receipt owner.
    const completeExit = (code: number | null, signal: NodeJS.Signals | null, startupError?: Error): void => {
      if (this.process !== child) return;
      const wasReady = this.serverReady;
      log.info(`${backendLabel} process exited: code=${code}, signal=${signal}`);
      this.serverReady = false;
      this.terminalExit = { child, outcome: { code, signal, startupError } };
      this.process = null;
      this.clearHealthCheckTimer();
      this.clearUnresponsiveKillTimer();
      this.consecutiveHealthFailures = 0;
      this.closeAllUpdateStreams();
      this.clearAllUpdateStreamReconnectTimers();
      if (!wasReady) {
        for (const cancel of [...this.pendingRpcCalls]) cancel();
      }
      this.lifecycleObserver.onExit?.(`the backend exited (code=${code}, signal=${signal})`);

      // Continue an admitted runtime-recovery chain even if its replacement
      // fails before readiness. Initial startup refusals never begin this chain.
      if (
        !this.isShuttingDown &&
        (wasReady || this.restartCount > 0) &&
        this.options.autoRestart &&
        this.restartCount < this.options.maxRestarts
      ) {
        this.scheduleRestart(backendLabel);
      }
    };
    child.on('exit', (code, signal) => completeExit(code, signal));
    child.on('close', (code, signal) => {
      const failure = this.failedStarts.get(child);
      if (failure) completeExit(code, signal, failure);
    });

    // Handle process error
    child.on('error', (error) => {
      if (this.process !== child) return;
      if (child.pid === undefined) this.failedStarts.set(child, error);
      this.serverReady = false;
      log.error(`${backendLabel} process error:`, error);
    });

    // Wait for the server to be ready
    try {
      await this.waitForReady(closedBeforeReady, announced);
    } finally {
      child.removeListener('close', startupClosed);
    }
    if (this.isShuttingDown || this.process !== child) {
      throw new Error('Backend bridge stopped during startup');
    }

    // Start health check interval
    this.consecutiveHealthFailures = 0;
    this.startHealthCheck();

    // Reset restart counter on successful start
    this.restartCount = 0;
    this.serverReady = true;
    this.terminalExit = null;

    this.resumeListeningUpdateStreams();

    log.info(`${backendLabel} backend bridge started successfully`);
    this.lifecycleObserver.onReady?.();
  }

  /**
   * Wait for the RPC server to be ready
   */
  private async waitForReady(
    closedBeforeReady: Promise<never>,
    announced: Promise<number>,
  ): Promise<void> {
    const volume = this.options.libraryVolume !== undefined;
    const timeout = volume ? LIBRARY_VOLUME_READINESS_TIMEOUT_MS : BACKEND_READINESS_TIMEOUT_MS;
    const startTime = Date.now();
    // The user sees this reason on the recovery screen, so it says what
    // happened rather than guessing at a cause.
    const notReady = () => new BackendStartupError(
      'backend-unavailable',
      volume
        ? `The drive did not answer within ${Math.round(timeout / 1000)} seconds.`
        : `The library backend did not finish starting within ${Math.round(timeout / 1000)} seconds.`
    );
    // One deadline bounds the whole startup, a hung health request included,
    // so main can order its presentation watchdog after it.
    let deadline: BridgeTimer | undefined;
    const expired = new Promise<never>((_resolve, reject) => {
      deadline = this.timerController.setTimeout(() => reject(notReady()), timeout);
    });
    void expired.catch(() => {});
    try {
      // The bound port comes only from our child's own readiness line.
      this.port = await Promise.race([announced, closedBeforeReady, expired]);
      log.info(`Backend bridge listening on port ${this.port}`);

      while (Date.now() - startTime < timeout) {
        if (this.isShuttingDown || !this.process) {
          if (!this.isShuttingDown) await closedBeforeReady;
          throw new Error('Backend bridge stopped during startup');
        }
        try {
          const healthy = await Promise.race([this.healthCheck(), closedBeforeReady, expired]);
          if (healthy) {
            return;
          }
        } catch (error) {
          if (error instanceof BackendStartupError) throw error;
        }
        await Promise.race([this.delay(100, closedBeforeReady), expired]);
      }

      throw notReady();
    } finally {
      if (deadline !== undefined) this.timerController.clearTimeout(deadline);
    }
  }

  /**
   * Perform a health check
   */
  private async healthCheck(): Promise<boolean> {
    try {
      const response = await this.call('health_check', {}) as { status?: string; launch_nonce?: string } | null;
      // Only our own child echoes our launch nonce; anything else on the
      // port is not this backend.
      return response !== null && response?.status === 'ok'
        && (this.launchNonce === null || response.launch_nonce === this.launchNonce);
    } catch {
      return false;
    }
  }

  /**
   * Start periodic health checks
   */
  private startHealthCheck(): void {
    const backendLabel = 'Rust';
    this.clearHealthCheckTimer();
    this.healthCheckTimer = this.timerController.setTimeout(async () => {
      this.healthCheckTimer = null;
      if (this.isShuttingDown) {
        return;
      }

      const child = this.process;
      const healthy = await this.healthCheck();
      if (this.isShuttingDown || !child || this.process !== child) {
        return;
      }
      if (healthy) {
        this.consecutiveHealthFailures = 0;
      } else {
        this.consecutiveHealthFailures += 1;
        log.warn(`${backendLabel} health check failed (${this.consecutiveHealthFailures}/${HEALTH_FAILURES_BEFORE_RESTART})`);
        if (this.consecutiveHealthFailures >= HEALTH_FAILURES_BEFORE_RESTART) {
          this.restartUnresponsiveBackend(child, backendLabel);
          return;
        }
      }

      this.startHealthCheck();
    }, HEALTH_CHECK_INTERVAL_MS);
  }

  /**
   * End a backend that stopped answering health checks. Its exit takes the
   * same restart path as a crash (bounded by `maxRestarts`).
   */
  private restartUnresponsiveBackend(child: ChildProcess, backendLabel: string): void {
    this.consecutiveHealthFailures = 0;
    log.error(`${backendLabel} backend failed ${HEALTH_FAILURES_BEFORE_RESTART} consecutive health checks; restarting it`);
    // Unix: ask first, then force. Windows kill() always terminates.
    const graceful = process.platform !== 'win32';
    try {
      child.kill(graceful ? 'SIGTERM' : 'SIGKILL');
    } catch (error) {
      log.error(`Failed to signal unresponsive ${backendLabel} backend:`, error);
    }
    if (!graceful) return;
    this.clearUnresponsiveKillTimer();
    this.unresponsiveKillTimer = this.timerController.setTimeout(() => {
      this.unresponsiveKillTimer = null;
      if (this.process !== child || this.isShuttingDown) return;
      try {
        child.kill('SIGKILL');
      } catch (error) {
        log.error(`Failed to force-stop unresponsive ${backendLabel} backend:`, error);
      }
    }, this.options.shutdownForceWaitMs);
  }

  private clearUnresponsiveKillTimer(): void {
    if (this.unresponsiveKillTimer) {
      this.timerController.clearTimeout(this.unresponsiveKillTimer);
      this.unresponsiveKillTimer = null;
    }
  }

  /**
   * Stop one captured child. The shutdown RPC only acknowledges admission;
   * natural exit code 0 is the backend's receipt for completed owned cleanup.
   * Replay the same outcome for captured child and startup owners, including failure.
   */
  stop(): Promise<void> {
    const child = this.process ?? this.terminalExit?.child ?? null;
    const startup = this.startPromise;
    if (this.stopOperation && (!this.stopOperation.settled
      || ((this.stopOperation.child === child || !child)
        && (!startup || this.stopOperation.startup === startup)))) {
      return this.stopOperation.promise;
    }
    let resolve!: () => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<void>((res, rej) => { resolve = res; reject = rej; });
    const operation = { child, startup, promise, settled: false };
    this.stopOperation = operation;
    this.isShuttingDown = true;
    this.serverReady = false;
    void this.stopChild(operation.child, operation.startup).then(() => {
      operation.settled = true;
      resolve();
    }, (error: unknown) => {
      operation.settled = true;
      reject(error);
    });
    return promise;
  }

  private async stopChild(child: ChildProcess | null, starting: Promise<void> | null): Promise<void> {
    let exit: BackendExit | null = null;
    let recordExit!: (code: number | null, signal: NodeJS.Signals | null, startupError?: Error) => void;
    const exited = new Promise<'exited'>((resolve) => {
      recordExit = (code, signal, startupError) => {
        exit = { code, signal, startupError };
        resolve('exited');
      };
    });
    // Observe before cancelling requests or sending RPC/signals: each can race exit.
    const recordFailedStart = (code: number | null, signal: NodeJS.Signals | null): void => {
      const failure = child ? this.failedStarts.get(child) : undefined;
      if (failure) recordExit(code, signal, failure);
    };
    child?.once('exit', recordExit);
    child?.once('close', recordFailedStart);
    const terminal = this.terminalExit;
    if (child && terminal?.child === child) {
      recordExit(terminal.outcome.code, terminal.outcome.signal, terminal.outcome.startupError);
    } else if (child && !this.failedStarts.has(child)
      && (child.exitCode !== null || child.signalCode !== null)) {
      recordExit(child.exitCode, child.signalCode);
    }
    let graceTimer: BridgeTimer | null = null;
    let forceTimer: BridgeTimer | null = null;
    let forced = false;
    let signalFailure: unknown;
    try {
      this.clearHealthCheckTimer();
      this.clearUnresponsiveKillTimer();
      this.clearRestartTimer();
      this.stopModelLibraryUpdateStream();
      this.stopModelDownloadUpdateStream();
      this.stopRuntimeProfileUpdateStream();
      this.stopServingStatusUpdateStream();
      this.stopStatusTelemetryUpdateStream();
      this.stopConnectorUpdateStream();
      this.stopRemoteProviderUpdateStream();
      for (const cancel of [...this.pendingRpcCalls]) cancel();
      if (!child && !starting) return;

      log.info('Stopping Rust backend bridge...');
      const graceExpired = new Promise<'expired'>((resolve) => {
        graceTimer = this.timerController.setTimeout(() => resolve('expired'), this.options.shutdownGraceMs);
      });
      const settleStartup = async (): Promise<void> => {
        if (starting) {
          const settled = await Promise.race([
            starting.then(() => true, () => true),
            graceExpired.then(() => false),
          ]);
          if (!settled) throw new Error('Backend startup settlement unconfirmed; cleanup incomplete');
        }
      };
      if (!child) {
        await settleStartup();
        return;
      }
      if (!exit) {
        // A backend that never announced its port cannot be asked; port 0
        // would send the request to whatever listens on the default HTTP port.
        const acknowledgement = this.port === 0
          ? Promise.resolve('rpc-failed' as const)
          : this.call('shutdown', {}).then((result) => {
            // Coordinated internal RPC contract: no managed-process completion counts.
            if (!result || typeof result !== 'object' || Array.isArray(result)
              || !('status' in result) || result.status !== 'shutting_down'
              || Object.keys(result).length !== 1) {
              throw new Error('Invalid backend shutdown acknowledgement');
            }
            return 'acknowledged' as const;
          }).catch((error: unknown) => {
            log.warn('Backend shutdown RPC unavailable:', error);
            return 'rpc-failed' as const;
          });
        const first = await Promise.race([exited, graceExpired, acknowledgement]);
        // Without an accepted RPC, closing stdin is the backend's own shutdown
        // request (--exit-on-stdin-eof) on every platform; it is the only one
        // on Windows, where kill() terminates. Unix SIGTERM is a second one.
        if (first === 'rpc-failed' && !exit && !this.failedStarts.has(child)) {
          child.stdin?.end();
          if (process.platform !== 'win32') {
            try {
              if (!child.kill('SIGTERM')) signalFailure = new Error('SIGTERM was not delivered');
            } catch (error) {
              signalFailure = error;
            }
          }
        }
        if (!exit && first !== 'expired') await Promise.race([exited, graceExpired]);
      }
      // Cancel a hanging shutdown transport even when exit wins the RPC race.
      for (const cancel of [...this.pendingRpcCalls]) cancel();
      if (!exit) {
        if (this.failedStarts.has(child)) {
          throw new Error('Backend failed-start closure unconfirmed; cleanup incomplete', { cause: this.failedStarts.get(child) });
        }
        forced = true;
        const forceExpired = new Promise<'expired'>((resolve) => {
          forceTimer = this.timerController.setTimeout(() => resolve('expired'), this.options.shutdownForceWaitMs);
        });
        try {
          if (!child.kill('SIGKILL')) signalFailure = new Error('SIGKILL was not delivered');
        } catch (error) {
          signalFailure = error;
        }
        await Promise.race([exited, forceExpired]);
      }
      await settleStartup();
      // The callback owns mutation; read its observed terminal receipt here.
      const observed = exit as BackendExit | null;
      if (!observed) {
        throw new Error('Backend exit unconfirmed after forced termination; cleanup incomplete', { cause: signalFailure });
      }
      if (this.process === child) {
        this.terminalExit = { child, outcome: observed };
        this.process = null;
      }
      this.restartCount = 0;
      if (observed.startupError) {
        throw new Error('Backend failed to start; cleanup observed after process closure', { cause: observed.startupError });
      }
      if (forced) {
        throw new Error(`Backend exit observed after forced termination attempt (code=${observed.code}, signal=${observed.signal}); cleanup unconfirmed`, { cause: signalFailure });
      }
      if (observed.code !== 0 || observed.signal !== null) {
        throw new Error(`Backend exited with code=${observed.code}, signal=${observed.signal}; cleanup failed`);
      }
      log.info('Rust backend bridge stopped');
    } finally {
      child?.removeListener('exit', recordExit);
      child?.removeListener('close', recordFailedStart);
      if (graceTimer !== null) this.timerController.clearTimeout(graceTimer);
      if (forceTimer !== null) this.timerController.clearTimeout(forceTimer);
      for (const cancel of [...this.pendingRpcCalls]) cancel();
    }
  }

  startModelLibraryUpdateStream(
    listener: ModelLibraryUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.modelLibraryUpdateStream.start(listener, errorListener);
  }

  stopModelLibraryUpdateStream(): void {
    this.modelLibraryUpdateStream.stop();
  }

  startModelDownloadUpdateStream(
    listener: ModelDownloadUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.modelDownloadUpdateStream.start(listener, errorListener);
  }

  stopModelDownloadUpdateStream(): void {
    this.modelDownloadUpdateStream.stop();
  }

  startRuntimeProfileUpdateStream(
    listener: RuntimeProfileUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.runtimeProfileUpdateStream.start(listener, errorListener);
  }

  stopRuntimeProfileUpdateStream(): void {
    this.runtimeProfileUpdateStream.stop();
  }

  startServingStatusUpdateStream(
    listener: ServingStatusUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.servingStatusUpdateStream.start(listener, errorListener);
  }

  stopServingStatusUpdateStream(): void {
    this.servingStatusUpdateStream.stop();
  }

  startStatusTelemetryUpdateStream(
    listener: StatusTelemetryUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.statusTelemetryUpdateStream.start(listener, errorListener);
  }

  stopStatusTelemetryUpdateStream(): void {
    this.statusTelemetryUpdateStream.stop();
  }

  startConnectorUpdateStream(
    listener: ConnectorUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.connectorUpdateStream.start(listener, errorListener);
  }

  stopConnectorUpdateStream(): void {
    this.connectorUpdateStream.stop();
  }

  startRemoteProviderUpdateStream(
    listener: RemoteProviderUpdateListener,
    errorListener?: StreamErrorListener
  ): void {
    this.remoteProviderUpdateStream.start(listener, errorListener);
  }

  stopRemoteProviderUpdateStream(): void {
    this.remoteProviderUpdateStream.stop();
  }

  private resumeListeningUpdateStreams(): void {
    this.modelLibraryUpdateStream.resumeIfListening();
    this.modelDownloadUpdateStream.resumeIfListening();
    this.runtimeProfileUpdateStream.resumeIfListening();
    this.servingStatusUpdateStream.resumeIfListening();
    this.statusTelemetryUpdateStream.resumeIfListening();
    this.connectorUpdateStream.resumeIfListening();
    this.remoteProviderUpdateStream.resumeIfListening();
  }

  private closeAllUpdateStreams(): void {
    this.modelLibraryUpdateStream.close();
    this.modelDownloadUpdateStream.close();
    this.runtimeProfileUpdateStream.close();
    this.servingStatusUpdateStream.close();
    this.statusTelemetryUpdateStream.close();
    this.connectorUpdateStream.close();
    this.remoteProviderUpdateStream.close();
  }

  private clearAllUpdateStreamReconnectTimers(): void {
    this.modelLibraryUpdateStream.clearReconnectTimer();
    this.modelDownloadUpdateStream.clearReconnectTimer();
    this.runtimeProfileUpdateStream.clearReconnectTimer();
    this.servingStatusUpdateStream.clearReconnectTimer();
    this.statusTelemetryUpdateStream.clearReconnectTimer();
    this.connectorUpdateStream.clearReconnectTimer();
    this.remoteProviderUpdateStream.clearReconnectTimer();
  }

  private clearHealthCheckTimer(): void {
    if (this.healthCheckTimer) {
      this.timerController.clearTimeout(this.healthCheckTimer);
      this.healthCheckTimer = null;
    }
  }

  private clearRestartTimer(): void {
    if (this.restartTimer) {
      this.timerController.clearTimeout(this.restartTimer);
      this.restartTimer = null;
    }
  }

  private scheduleRestart(backendLabel: string): void {
    this.clearRestartTimer();
    this.restartCount++;
    log.info(`Restarting ${backendLabel} process (attempt ${this.restartCount}/${this.options.maxRestarts})`);
    this.restartTimer = this.timerController.setTimeout(() => {
      this.restartTimer = null;
      if (this.isShuttingDown) return;
      const restart = (): void => {
        if (this.isShuttingDown || this.process) return;
        void this.start().catch((error: unknown) => {
          log.error(`Failed to restart ${backendLabel} process:`, error);
        });
      };
      if (this.startPromise) void this.startPromise.then(restart, restart);
      else restart();
    }, 1000 * this.restartCount);
  }

  private async delay(delayMs: number, closedBeforeReady: Promise<never>): Promise<void> {
    let timer: BridgeTimer | undefined;
    try {
      await Promise.race([new Promise<void>((resolve) => {
        timer = this.timerController.setTimeout(resolve, delayMs);
      }), closedBeforeReady]);
    } finally {
      if (timer !== undefined) this.timerController.clearTimeout(timer);
    }
  }

  /**
   * Make an RPC call to the backend
   */
  async call(method: string, params: Record<string, unknown>): Promise<unknown> {
    const sourceCall = isS3ImportMethod(method);
    try {
      return await this.callRequest(method, params, sourceCall);
    } catch (error) {
      // S3 failures cross IPC without their cause on purpose: it can carry
      // credentials or transport detail (see s3-import-rpc.ts).
      // eslint-disable-next-line preserve-caught-error
      if (sourceCall) throw new Error(S3_RPC_FAILURE);
      throw error;
    }
  }

  private async callRequest(method: string, params: Record<string, unknown>, sourceCall: boolean): Promise<unknown> {
    // A reply must never echo a credential the request carried.
    const secrets = sourceCall ? requestSecrets(params) : [];
    if (this.isShuttingDown && method !== 'shutdown') {
      throw new Error('Backend bridge stopping');
    }
    if (!this.process) {
      throw new Error('Backend bridge not running');
    }
    return new Promise((resolve, reject) => {
      const requestId = Date.now();
      let requestBody = JSON.stringify({
        jsonrpc: '2.0',
        method,
        params,
        id: requestId,
      });
      const requestTimeoutMs = rpcRequestTimeoutMs(method);
      let deadline: BridgeTimer | null = null;
      let settled = false;
      let cancelPending: (() => void) | null = null;
      const finish = (error: Error | null, result?: unknown): void => {
        if (settled) return;
        settled = true;
        if (cancelPending) this.pendingRpcCalls.delete(cancelPending);
        if (deadline !== null) {
          this.timerController.clearTimeout(deadline);
          deadline = null;
        }
        if (error) reject(error);
        else resolve(result);
      };

      const options: http.RequestOptions = {
        hostname: '127.0.0.1',
        port: this.port,
        path: '/rpc',
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'Content-Length': Buffer.byteLength(requestBody),
        },
        ...(requestTimeoutMs === null ? {} : { timeout: requestTimeoutMs }),
        ...(sourceCall ? { agent: new http.Agent({ proxyEnv: {}, keepAlive: false }) } : {}),
      };

      const req = http.request(options, (res) => {
        let data = '';
        let responseBytes = 0;
        if (sourceCall) res.setEncoding('utf8');

        res.on('data', (chunk: string | Buffer) => {
          if (settled) return;
          if (sourceCall) {
            responseBytes += Buffer.byteLength(chunk);
            if (responseBytes > S3_RPC_RESPONSE_LIMIT) {
              data = '';
              finish(new Error(S3_RPC_FAILURE));
              req.destroy();
              return;
            }
          }
          data += chunk.toString();
        });

        res.on('end', () => {
          try {
            const response: RPCResponse & { jsonrpc?: unknown; id?: unknown } = JSON.parse(data);
            if (sourceCall && (!response || typeof response !== 'object' || Array.isArray(response)
              || res.statusCode !== 200 || response.jsonrpc !== '2.0' || response.id !== requestId
              || Object.keys(response).some(key => !['jsonrpc', 'id', 'result', 'error'].includes(key))
              || Object.hasOwn(response, 'result') === Object.hasOwn(response, 'error'))) {
              throw new Error(S3_RPC_FAILURE);
            }
            if (response.error) {
              if (sourceCall) {
                finish(new Error(S3_RPC_FAILURE));
                return;
              }
              // Handle both string errors and JSON-RPC error objects
              const errorMessage = typeof response.error === 'string'
                ? response.error
                : response.error.message || JSON.stringify(response.error);
              finish(new Error(errorMessage));
            } else {
              finish(null, sourceCall ? decodeS3ImportRpcResult(method, response.result, secrets) : response.result);
            }
          } catch {
            // Never echo the body: it can carry backend diagnostics.
            finish(new Error(sourceCall
              ? S3_RPC_FAILURE
              : `Invalid JSON-RPC response for ${method} (HTTP ${res.statusCode ?? 'unknown'}, ${Buffer.byteLength(data)} bytes)`));
          } finally {
            data = '';
          }
        });
        res.on('error', (error) => {
          finish(new Error(`RPC response failed: ${error.message}`));
        });
        res.on('aborted', () => {
          finish(new Error('RPC response aborted'));
        });
      });

      req.on('error', (error) => {
        finish(new Error(`RPC request failed: ${error.message}`));
      });

      req.on('timeout', () => {
        if (settled) return;
        finish(new Error('RPC request timeout'));
        req.destroy();
      });

      cancelPending = () => {
        if (settled) return;
        finish(new Error('Backend bridge stopped'));
        req.destroy();
      };
      this.pendingRpcCalls.add(cancelPending);
      if (requestTimeoutMs !== null) {
        deadline = this.timerController.setTimeout(() => {
          if (settled) return;
          finish(new Error('RPC request timeout'));
          req.destroy();
        }, requestTimeoutMs);
      }

      try {
        req.write(requestBody);
        req.end();
      } catch (error) {
        finish(error instanceof Error ? error : new Error(String(error)));
        req.destroy();
      } finally {
        // Drop the only reference to a body that can carry S3 credentials.
        // eslint-disable-next-line no-useless-assignment
        requestBody = '';
      }
    });
  }

  /**
   * Check if the bridge is running
   */
  isRunning(): boolean {
    return this.process !== null && this.serverReady;
  }

  /**
   * Get the RPC server port
   */
  getPort(): number {
    return this.port;
  }
}
