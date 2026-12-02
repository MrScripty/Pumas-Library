import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { mkdtempSync, readFileSync, readdirSync, existsSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import {
  artifactIdFromUrl,
  createArtifactHandler,
  saveArtifact,
  suggestedArtifactName,
} from '../dist/generated-artifacts.js';

const ID = '0123456789abcdef0123456789abcdef';
const BYTES = Buffer.from([0x1a, 0x45, 0xdf, 0xa3, 1, 2, 3]);

async function withBackend(run) {
  const requests = [];
  const server = createServer((request, response) => {
    requests.push(request.url);
    if (request.url === `/v1/artifacts/${ID}`) {
      response.writeHead(200, { 'Content-Type': 'video/webm', 'Content-Length': String(BYTES.length) });
      response.end(BYTES);
      return;
    }
    response.writeHead(404, { 'Content-Type': 'application/json' });
    response.end(JSON.stringify({ error: { code: 'artifact_not_found', message: 'no generated artifact has id x' } }));
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    await run(server.address().port, requests);
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
}

test('only an exact pumas-artifact://<id> address names an artifact', () => {
  assert.equal(artifactIdFromUrl(`pumas-artifact://${ID}`), ID);
  assert.equal(artifactIdFromUrl(`pumas-artifact://${ID}/`), ID);
  for (const url of [
    `pumas-artifact://${ID.toUpperCase()}`, `pumas-artifact://${ID}/../x`, `pumas-artifact://${ID}?a=1`,
    `pumas-artifact://${ID}#x`, `pumas-artifact://user@${ID}`, `pumas-artifact://${ID}:80`,
    `https://${ID}`, 'pumas-artifact://short', 'not a url',
  ]) {
    assert.equal(artifactIdFromUrl(url), null, url);
  }
});

test('the scheme streams the backend artifact route and carries refusals with their reason', async () => {
  await withBackend(async (port, requests) => {
    const handler = createArtifactHandler(() => port);
    const ok = await handler(new Request(`pumas-artifact://${ID}`));
    assert.equal(ok.status, 200);
    assert.equal(ok.headers.get('content-type'), 'video/webm');
    assert.deepEqual(Buffer.from(await ok.arrayBuffer()), BYTES);

    const missing = await handler(new Request('pumas-artifact://ffffffffffffffffffffffffffffffff'));
    assert.equal(missing.status, 404);
    assert.equal(await missing.text(), 'no generated artifact has id x');

    assert.equal((await handler(new Request(`pumas-artifact://${ID}`, { method: 'POST', body: 'x' }))).status, 405);
    assert.equal((await handler(new Request('pumas-artifact://nope'))).status, 404);
    // Only the one artifact route is ever requested from the backend.
    assert.deepEqual(requests, [`/v1/artifacts/${ID}`, '/v1/artifacts/ffffffffffffffffffffffffffffffff']);
  });
  const stopped = await createArtifactHandler(() => null)(new Request(`pumas-artifact://${ID}`));
  assert.equal(stopped.status, 503);
});

test('saving writes the artifact bytes and reports a missing artifact with its reason', async () => {
  const directory = mkdtempSync(join(tmpdir(), 'pumas-artifact-'));
  await withBackend(async (port) => {
    const target = join(directory, 'clip.webm');
    assert.deepEqual(await saveArtifact(port, ID, target), { status: 'saved', path: target });
    assert.deepEqual(readFileSync(target), BYTES);
    const other = join(directory, 'missing.webm');
    assert.deepEqual(await saveArtifact(port, 'ffffffffffffffffffffffffffffffff', other),
      { status: 'failed', reason: 'no generated artifact has id x' });
    assert.equal(existsSync(other), false);
    // A failed save leaves an existing file and no partial file behind.
    writeFileSync(other, 'keep me');
    assert.equal((await saveArtifact(port, 'ffffffffffffffffffffffffffffffff', other)).status, 'failed');
    assert.equal(readFileSync(other, 'utf8'), 'keep me');
    // A successful save replaces it whole.
    assert.equal((await saveArtifact(port, ID, other)).status, 'saved');
    assert.deepEqual(readFileSync(other), BYTES);
    assert.deepEqual(readdirSync(directory).sort(), ['clip.webm', 'missing.webm']);
  });
  assert.equal((await saveArtifact(null, ID, join(directory, 'x'))).status, 'failed');
});

test('the suggested file name is a plain base name', () => {
  assert.equal(suggestedArtifactName(ID, 'video.webm'), 'video.webm');
  assert.equal(suggestedArtifactName(ID, '../../etc/passwd'), 'passwd');
  assert.equal(suggestedArtifactName(ID, 'C:\\x\\mesh.glb'), 'mesh.glb');
  assert.equal(suggestedArtifactName(ID, '..'), ID);
  assert.equal(suggestedArtifactName(ID, 7), ID);
});
