import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { once } from 'node:events';
import test from 'node:test';
import { cardAssetPath, createCardAssetHandler } from '../dist/card-assets.js';

const ID = '0123456789abcdef0123456789abcdef';
const ADDRESS = `pumas-card-asset://asset/llm%2Facme%2Fmodel/${ID}`;
const PATH = `/model-card-assets?model_id=llm%2Facme%2Fmodel&asset_id=${ID}`;

test('only an exact card asset address names a backend path', () => {
  assert.equal(cardAssetPath(ADDRESS), PATH);
  // A model id cannot add to the query.
  assert.equal(
    cardAssetPath(`pumas-card-asset://asset/a%26asset_id%3Dx%23/${ID}`),
    `/model-card-assets?model_id=a%26asset_id%3Dx%23&asset_id=${ID}`,
  );
  for (const url of [
    `pumas-card-asset://other/llm%2Facme%2Fmodel/${ID}`, `pumas-card-asset://asset/llm/acme/${ID}`,
    `pumas-card-asset://asset//${ID}`, `pumas-card-asset://asset/${ID}`, `${ADDRESS}/x`, `${ADDRESS}?a=1`,
    `${ADDRESS}#x`, `pumas-card-asset://user@asset/m/${ID}`, `pumas-card-asset://asset:80/m/${ID}`,
    `pumas-card-asset://asset/m/${ID.toUpperCase()}`, `pumas-card-asset://asset/%zz/${ID}`,
    `pumas-artifact://asset/m/${ID}`, `https://asset/m/${ID}`, 'not a url',
  ]) {
    assert.equal(cardAssetPath(url), null, url);
  }
});

test('the scheme streams the card asset route, forwards a seek and carries refusals', async () => {
  const requests = [];
  const server = createServer((request, response) => {
    requests.push([request.url, request.headers.range]);
    if (request.url !== PATH) {
      response.writeHead(404, { 'Content-Type': 'application/json' });
      response.end(JSON.stringify({ error: { code: 'not_stored', message: 'No file is stored' } }));
      return;
    }
    const headers = {
      'Content-Type': 'video/mp4', 'X-Content-Type-Options': 'nosniff', 'Accept-Ranges': 'bytes', 'Set-Cookie': 'a=b',
    };
    if (request.headers.range) {
      response.writeHead(206, { ...headers, 'Content-Range': 'bytes 1-2/4' });
      response.end('bc');
      return;
    }
    response.writeHead(200, headers);
    response.end('abcd');
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  try {
    const handler = createCardAssetHandler(() => server.address().port);
    const whole = await handler(new Request(ADDRESS));
    assert.equal(whole.status, 200);
    assert.equal(whole.headers.get('content-type'), 'video/mp4');
    assert.equal(whole.headers.get('x-content-type-options'), 'nosniff');
    assert.equal(whole.headers.get('set-cookie'), null);
    assert.equal(await whole.text(), 'abcd');

    const part = await handler(new Request(ADDRESS, { headers: { Range: 'bytes=1-2' } }));
    assert.equal(part.status, 206);
    assert.equal(part.headers.get('content-range'), 'bytes 1-2/4');
    assert.equal(await part.text(), 'bc');

    const missing = await handler(new Request(`pumas-card-asset://asset/other/${ID}`));
    assert.equal(missing.status, 404);
    assert.equal(await missing.text(), 'No file is stored');

    assert.equal((await handler(new Request(ADDRESS, { method: 'POST', body: 'x' }))).status, 405);
    assert.equal((await handler(new Request('pumas-card-asset://nope'))).status, 404);
    assert.deepEqual(requests, [
      [PATH, undefined], [PATH, 'bytes=1-2'], [`/model-card-assets?model_id=other&asset_id=${ID}`, undefined],
    ]);
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
  assert.equal((await createCardAssetHandler(() => null)(new Request(ADDRESS))).status, 503);
});
