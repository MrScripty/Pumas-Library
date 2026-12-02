import assert from 'node:assert/strict';
import test from 'node:test';
import { validateApiCallPayload } from '../dist/ipc-validation.js';
import { decodeS3SourcesOutcome } from '../dist/s3-sources-contract.js';
import { decodeS3ImportRpcResult, isS3ImportMethod, receiveS3ImportRpc, S3_RPC_FAILURE } from '../dist/s3-import-rpc.js';

const ID = '00000000-0000-4000-8000-000000000001';
const SECRET = 'synthetic-source-secret';
const config = { name: 'Fixture models', uri: 's3://fixture-bucket/models', region: 'us-east-1', credentials: { mode: 'keychain' } };
const credentials = { access_key_id: 'SYNTHETICKEY', secret_access_key: SECRET };
const source = {
  id: ID, name: 'Fixture models', uri: 's3://fixture-bucket/models', endpoint: null, region: 'us-east-1',
  addressing: null, allow_loopback_http: false, credentials: { mode: 'keychain' }, has_stored_secret: true,
};

test('saved-source methods share the credential-safe S3 transport', () => {
  for (const method of ['list_s3_sources', 'create_s3_source', 'update_s3_source', 'delete_s3_source', 'start_s3_source_import']) {
    assert.ok(isS3ImportMethod(method), method);
  }
});

test('saved-source requests are closed, copied and never echo a submitted secret', () => {
  const created = validateApiCallPayload('create_s3_source', { config, credentials });
  assert.deepEqual(JSON.parse(JSON.stringify(created.params)), {
    config: { ...config, endpoint: null, addressing: null, allow_loopback_http: false },
    credentials,
  });
  assert.ok(Object.isFrozen(created.params));
  assert.notEqual(created.params.config, config);
  assert.deepEqual(validateApiCallPayload('update_s3_source', { id: ID, config: { ...config, credentials: { mode: 'profile', profile: 'work' } } }).params.config.credentials,
    { mode: 'profile', profile: 'work' });
  assert.deepEqual(validateApiCallPayload('delete_s3_source', { id: ID }).params, { id: ID });
  assert.deepEqual(validateApiCallPayload('list_s3_sources', {}).params, {});
  const imported = validateApiCallPayload('start_s3_source_import', {
    operation_id: ID, source_id: ID, family: 'fixture', official_name: 'Fixture', model_type: 'embedding', pipeline_tag: 'feature-extraction',
  }).params;
  assert.equal(imported.model_type, 'embedding');
  assert.equal(imported.primary, undefined);

  for (const [method, params] of [
    ['create_s3_source', { config, credentials: { ...credentials, secret_access_key: `${SECRET}\n` } }],
    ['create_s3_source', { config, credentials, saved: true }],
    ['create_s3_source', { config: { ...config, secret: SECRET } }],
    ['create_s3_source', { config: { ...config, credentials: { mode: 'keychain', secret: SECRET } } }],
    ['create_s3_source', { config: { ...config, addressing: 'auto' } }],
    ['update_s3_source', { id: 'not-a-uuid', config }],
    ['delete_s3_source', { id: ID, extra: 1 }],
    ['list_s3_sources', { id: ID }],
    ['start_s3_source_import', { operation_id: ID, source_id: ID, family: '', official_name: 'x' }],
  ]) {
    assert.throws(() => validateApiCallPayload(method, params), (error) => !String(error).includes(SECRET), method);
  }
});

test('saved-source results decode closed and keep the reason without any request secret', () => {
  const listed = decodeS3SourcesOutcome({ status: 'listed', sources: [source], keychain: { status: 'unavailable', reason: 'no Secret Service is running' } });
  assert.equal(listed.status, 'valid');
  assert.equal(listed.value.sources[0].has_stored_secret, true);
  assert.equal(listed.value.keychain.reason, 'no Secret Service is running');
  // A source that would carry a secret back is refused outright.
  assert.equal(decodeS3SourcesOutcome({ status: 'saved', source: { ...source, secret_access_key: SECRET } }).status, 'invalid');
  assert.equal(decodeS3SourcesOutcome({ status: 'deleted', deleted: true }).value.deleted, true);
  assert.equal(decodeS3SourcesOutcome({ status: 'other' }).status, 'invalid');

  const rejected = decodeS3SourcesOutcome({ status: 'rejected', error: { code: -32602, class: 'invalid_request',
    message: `Request parameters are invalid: secret ${SECRET} rejected\nby the keychain` } }, [SECRET]);
  assert.equal(rejected.value.error.message, 'Request parameters are invalid: secret [redacted] rejected by the keychain');
});

test('a saved-source import keeps its failure reason while other imports stay generic', () => {
  const sourceOperation = '00000000-0000-4000-8000-0000000000aa';
  const otherOperation = '00000000-0000-4000-8000-0000000000bb';
  decodeS3ImportRpcResult('start_s3_source_import', { status: 'running', operation_id: sourceOperation,
    progress: { phase: 'pending', downloaded_for_current_file: '0' } });
  const failed = (operation_id) => ({ status: 'finished', operation_id, result: { status: 'failed', retained_work: false,
    published_model_id: null, error: { code: -32010, class: 'unavailable', message: 'the AWS profile models-readonly was not found' } } });
  assert.equal(decodeS3ImportRpcResult('get_s3_model_import', failed(sourceOperation)).result.error.message,
    'the AWS profile models-readonly was not found');
  assert.equal(decodeS3ImportRpcResult('get_s3_model_import', failed(otherOperation)).result.error.message,
    'The S3 import request could not be completed.');
});

test('the receiving boundary keeps a source import refusal reason and fails closed otherwise', async () => {
  const refused = decodeS3ImportRpcResult('start_s3_source_import', { status: 'rejected',
    error: { code: -32602, class: 'invalid_request', message: 'the keychain holds no credentials for this source' } });
  assert.equal(refused.error.message, 'the keychain holds no credentials for this source');
  await assert.rejects(receiveS3ImportRpc('list_s3_sources', async () => ({ status: 'listed', sources: 'x' })),
    (error) => error.message === S3_RPC_FAILURE);
  const saved = await receiveS3ImportRpc('create_s3_source', async () => ({ status: 'rejected',
    error: { code: -32602, class: 'invalid_request', message: `bad key ${SECRET}` } }), [SECRET]);
  assert.ok(!JSON.stringify(saved).includes(SECRET));
});
