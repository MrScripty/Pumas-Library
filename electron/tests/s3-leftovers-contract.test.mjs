import test from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const { decodeS3ImportRpcResult, isS3ImportMethod } = require('../dist/s3-import-rpc.js');
const { validateApiCallPayload } = require('../dist/ipc-validation.js');

const id = 'c3f7d104-1234-4321-abcd-aaaaaaaaaaaa';
const plain = (value) => JSON.parse(JSON.stringify(value));
const leftover = {
  operation_id: id, state: 'not_published', path: '/data/.s3-import-1', file_count: 2, bytes: '5368709120',
  largest_file: 'model.safetensors', model_id: null, refusal: null,
};
const error = { code: -32603, class: 'internal', message: 'Permission denied' };

test('a discard names one operation and never a path', () => {
  assert.deepEqual(plain(validateApiCallPayload('discard_s3_import', { operation_id: id }).params), { operation_id: id });
  for (const params of [{}, { operation_id: null }, { operation_id: '../models' }, { operation_id: id, path: '/' }]) {
    assert.throws(() => validateApiCallPayload('discard_s3_import', params), /Invalid API params for method: discard_s3_import/);
  }
});

test('leftovers and discard outcomes pass the receiving boundary with their reasons', () => {
  const orphan = { ...leftover, operation_id: null, state: 'unknown', refusal: { reason: 'no_record', message: 'No record.' } };
  const accepted = {
    list_s3_import_leftovers: [
      { status: 'listed', leftovers: [leftover, orphan], omitted: 0 }, { status: 'failed', error }, { status: 'unavailable' },
    ],
    discard_s3_import: [
      { status: 'discarded', operation_id: id, freed_bytes: '5368709120' },
      { status: 'refused', operation_id: id, refusal: { reason: 'running', message: 'Still running.' } },
      { status: 'not_found', operation_id: id }, { status: 'failed', operation_id: id, error }, { status: 'unavailable' },
    ],
  };
  for (const [method, results] of Object.entries(accepted)) {
    assert.equal(isS3ImportMethod(method), true);
    for (const result of results) assert.deepEqual(plain(decodeS3ImportRpcResult(method, result)), result);
  }
  for (const [method, result] of [
    ['list_s3_import_leftovers', { status: 'listed', leftovers: [{ ...leftover, bytes: 5 }], omitted: 0 }],
    ['discard_s3_import', { status: 'discarded', operation_id: id, freed_bytes: '-1' }],
  ]) assert.throws(() => decodeS3ImportRpcResult(method, result), /S3 import RPC is unavailable/);
});
