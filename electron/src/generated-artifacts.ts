/**
 * Generated artifacts (videos, meshes) for the renderer.
 *
 * The backend owns the artifact store and serves each artifact at
 * `GET /v1/artifacts/{id}` on its loopback port. The renderer cannot reach
 * that origin (its CSP allows only `'self'`), so the main process exposes one
 * read-only scheme, `pumas-artifact://<id>`, that streams exactly that route,
 * and a save action that writes an artifact to a path the user picks.
 */
import type { IncomingMessage } from 'http';
import * as fs from 'fs';
import * as path from 'path';
import { randomUUID } from 'crypto';
import { pipeline } from 'stream/promises';
import { createBackendStreamHandler, errorReason, requestBackend } from './backend-stream';

export const ARTIFACT_SCHEME = 'pumas-artifact';

/** An artifact id is 32 lowercase hexadecimal characters (the backend's rule). */
const ARTIFACT_ID = /^[0-9a-f]{32}$/;

const UNREADABLE = 'the artifact could not be read';

function artifactPath(id: string): string {
  return `/v1/artifacts/${id}`;
}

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

/** The `pumas-artifact:` protocol handler, given the backend's current port. */
export function createArtifactHandler(getPort: () => number | null) {
  return createBackendStreamHandler({
    pathOf: (url) => {
      const id = artifactIdFromUrl(url);
      return id && artifactPath(id);
    },
    readOnly: 'generated artifacts are read-only',
    notAnAddress: 'not a generated artifact address',
    unreadable: UNREADABLE,
  }, getPort);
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
  let response: IncomingMessage;
  try {
    response = await requestBackend(port, artifactPath(id));
  } catch {
    return { status: 'failed', reason: 'the Pumas backend could not be reached' };
  }
  if (response.statusCode !== 200) {
    return { status: 'failed', reason: await errorReason(response, UNREADABLE) };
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
