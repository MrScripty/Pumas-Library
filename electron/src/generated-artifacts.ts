/**
 * Generated artifacts (videos, meshes) for the renderer.
 *
 * The backend owns the artifact store and serves each artifact at
 * `GET /v1/artifacts/{id}` on its loopback port. The renderer cannot reach
 * that origin (its CSP allows only `'self'`), so the main process exposes one
 * read-only scheme, `pumas-artifact://<id>`, that streams exactly that route,
 * and a save action that writes an artifact to a path the user picks.
 */
import * as http from 'http';
import * as fs from 'fs';
import * as path from 'path';
import { randomUUID } from 'crypto';
import { Readable } from 'stream';
import { pipeline } from 'stream/promises';

export const ARTIFACT_SCHEME = 'pumas-artifact';

/** An artifact id is 32 lowercase hexadecimal characters (the backend's rule). */
const ARTIFACT_ID = /^[0-9a-f]{32}$/;

/** The artifact id a `pumas-artifact://<id>` URL names, or null for any other URL. */
export function artifactIdFromUrl(raw: string): string | null {
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  if (url.protocol !== `${ARTIFACT_SCHEME}:` || url.username || url.password || url.port
    || url.search || url.hash || (url.pathname !== '' && url.pathname !== '/')) {
    return null;
  }
  return ARTIFACT_ID.test(url.hostname) ? url.hostname : null;
}

export function isArtifactId(value: unknown): value is string {
  return typeof value === 'string' && ARTIFACT_ID.test(value);
}

function refusal(status: number, message: string): Response {
  return new Response(message, { status, headers: { 'Content-Type': 'text/plain; charset=utf-8' } });
}

/**
 * Open the backend's artifact route directly: a loopback request never goes
 * through a configured proxy and never follows a redirect.
 */
function requestArtifact(port: number, id: string, signal?: AbortSignal): Promise<http.IncomingMessage> {
  return new Promise((resolve, reject) => {
    const request = http.get({
      hostname: '127.0.0.1',
      port,
      path: `/v1/artifacts/${id}`,
      agent: new http.Agent({ proxyEnv: {}, keepAlive: false }),
      signal,
    }, resolve);
    request.on('error', reject);
  });
}

async function errorReason(response: http.IncomingMessage): Promise<string> {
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
  return `the artifact could not be read (HTTP ${response.statusCode ?? 'unknown'})`;
}

/** The `pumas-artifact:` protocol handler, given the backend's current port. */
export function createArtifactHandler(getPort: () => number | null) {
  return async (request: Request): Promise<Response> => {
    if (request.method !== 'GET') return refusal(405, 'generated artifacts are read-only');
    const id = artifactIdFromUrl(request.url);
    if (!id) return refusal(404, 'not a generated artifact address');
    const port = getPort();
    if (!port) return refusal(503, 'the Pumas backend is not running');
    let response: http.IncomingMessage;
    try {
      response = await requestArtifact(port, id, request.signal);
    } catch {
      return refusal(503, 'the Pumas backend could not be reached');
    }
    if (response.statusCode !== 200) {
      return refusal(response.statusCode === 404 ? 404 : 502, await errorReason(response));
    }
    const headers = new Headers();
    const type = response.headers['content-type'];
    const length = response.headers['content-length'];
    if (typeof type === 'string') headers.set('Content-Type', type);
    if (typeof length === 'string') headers.set('Content-Length', length);
    return new Response(Readable.toWeb(response) as ReadableStream, { status: 200, headers });
  };
}

export type SaveArtifactOutcome =
  | { status: 'saved'; path: string }
  | { status: 'cancelled' }
  | { status: 'failed'; reason: string };

/** A file name for the save dialog: the backend's file name, or the id. */
export function suggestedArtifactName(id: string, name: unknown): string {
  if (typeof name !== 'string') return id;
  const base = name.split(/[\\/]/).pop() ?? '';
  // eslint-disable-next-line no-control-regex
  const clean = base.replace(/[\u0000-\u001f<>:"|?*]/g, '').trim().slice(0, 200);
  return clean && clean !== '.' && clean !== '..' ? clean : id;
}

/** Stream one artifact to `target`. The caller chose the path in a native dialog. */
export async function saveArtifact(port: number | null, id: string, target: string): Promise<SaveArtifactOutcome> {
  if (!port) return { status: 'failed', reason: 'the Pumas backend is not running' };
  let response: http.IncomingMessage;
  try {
    response = await requestArtifact(port, id);
  } catch {
    return { status: 'failed', reason: 'the Pumas backend could not be reached' };
  }
  if (response.statusCode !== 200) {
    return { status: 'failed', reason: await errorReason(response) };
  }
  // Write beside the target and replace it only after the whole artifact
  // arrived, so a failed save never removes or truncates an existing file.
  const partial = path.join(path.dirname(target), `.${path.basename(target)}.${randomUUID()}.partial`);
  try {
    await pipeline(response, fs.createWriteStream(partial, { flags: 'wx' }));
    await fs.promises.rename(partial, target);
    return { status: 'saved', path: target };
  } catch (error) {
    response.destroy();
    await fs.promises.rm(partial, { force: true }).catch(() => {});
    const code = (error as NodeJS.ErrnoException | null)?.code;
    return { status: 'failed', reason: `the file could not be written${code ? ` (${code})` : ''}` };
  }
}
