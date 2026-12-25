/**
 * Read-only schemes that show the renderer files the backend serves on its
 * loopback port. The renderer cannot reach that origin (its CSP allows only
 * `'self'` and these schemes), so the main process maps each scheme address
 * to exactly one backend route and streams the answer.
 */
import * as http from 'http';
import { Readable } from 'stream';

export interface BackendStream {
  /** The backend path for a scheme address, or null for any other address. */
  pathOf: (url: string) => string | null;
  /** Refusals, in the words of what the scheme shows. */
  readOnly: string;
  notAnAddress: string;
  unreadable: string;
}

/** Response headers passed on to the renderer. */
const PASSED_HEADERS = [
  'content-type', 'content-length', 'content-range', 'accept-ranges',
  'x-content-type-options', 'content-security-policy', 'cache-control',
];

function refusal(status: number, message: string): Response {
  return new Response(message, { status, headers: { 'Content-Type': 'text/plain; charset=utf-8' } });
}

/**
 * Open a backend route directly: a loopback request never goes through a
 * configured proxy and never follows a redirect.
 */
export function requestBackend(
  port: number,
  path: string,
  options: { headers?: http.OutgoingHttpHeaders; signal?: AbortSignal } = {},
): Promise<http.IncomingMessage> {
  return new Promise((resolve, reject) => {
    const request = http.get({
      hostname: '127.0.0.1',
      port,
      path,
      agent: new http.Agent({ proxyEnv: {}, keepAlive: false }),
      ...options,
    }, resolve);
    request.on('error', reject);
  });
}

/** The reason in the backend's error envelope, or `unreadable` with the status. */
export async function errorReason(response: http.IncomingMessage, unreadable: string): Promise<string> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of response) {
    const buffer = Buffer.isBuffer(chunk) ? chunk : Buffer.from(String(chunk));
    size += buffer.length;
    if (size > 64 * 1024) break;
    chunks.push(buffer);
  }
  try {
    const parsed: unknown = JSON.parse(Buffer.concat(chunks).toString('utf8'));
    const message = (parsed as { error?: { message?: unknown } } | null)?.error?.message;
    if (typeof message === 'string' && message.trim()) return message.trim().slice(0, 1024);
  } catch {
    // Not the backend's error envelope; report the status alone.
  }
  return `${unreadable} (HTTP ${response.statusCode ?? 'unknown'})`;
}

/** A protocol handler for one scheme, given the backend's current port. */
export function createBackendStreamHandler(stream: BackendStream, getPort: () => number | null) {
  return async (request: Request): Promise<Response> => {
    if (request.method !== 'GET') return refusal(405, stream.readOnly);
    const path = stream.pathOf(request.url);
    if (!path) return refusal(404, stream.notAnAddress);
    const port = getPort();
    if (!port) return refusal(503, 'the Pumas backend is not running');
    // A player seeks with a range; the backend decides whether to honour it.
    const range = request.headers.get('range');
    let response: http.IncomingMessage;
    try {
      response = await requestBackend(port, path, {
        headers: range ? { Range: range } : {},
        signal: request.signal,
      });
    } catch {
      return refusal(503, 'the Pumas backend could not be reached');
    }
    const status = response.statusCode;
    if (status !== 200 && status !== 206) {
      const reason = await errorReason(response, stream.unreadable);
      return refusal(status === 404 || status === 416 ? status : 502, reason);
    }
    const headers = new Headers();
    for (const name of PASSED_HEADERS) {
      const value = response.headers[name];
      if (typeof value === 'string') headers.set(name, value);
    }
    return new Response(Readable.toWeb(response) as ReadableStream, { status, headers });
  };
}
