import assert from 'node:assert/strict';
import test from 'node:test';
import {
  ALLOWED_RPC_METHODS,
  sanitizeOpenDialogOptions,
  validateApiCallPayload,
  validateExternalUrl,
} from '../dist/ipc-validation.js';

test('RPC method registry has stable unique method names', () => {
  assert.ok(ALLOWED_RPC_METHODS.length > 100);
  assert.deepEqual(
    [...new Set(ALLOWED_RPC_METHODS)],
    [...ALLOWED_RPC_METHODS]
  );
  assert.ok(ALLOWED_RPC_METHODS.includes('get_serving_status'));
  assert.ok(ALLOWED_RPC_METHODS.includes('serve_model'));
  // Bridge methods with no renderer caller were deleted (SF-01); the backend
  // keeps the RPC methods, but the renderer can no longer reach them.
  for (const method of ['get_status', 'torch_configure', 'get_app_status', 'call_plugin_endpoint',
    'install_version_dependencies', 'launch_version', 'health_check', 'shutdown', 'is_ollama_running']) {
    assert.ok(!ALLOWED_RPC_METHODS.includes(method), method);
    assert.throws(() => validateApiCallPayload(method, {}), /Unknown API method/);
  }
});

test('methods Rust decodes as empty refuse any parameter at the IPC boundary', () => {
  for (const method of ['clear_hf_token', 'clear_github_token', 'get_github_token_status', 'clean_broken_links', 'get_torch_runtime_options', 'get_models',
    'get_disk_space', 'list_model_downloads']) {
    assert.deepEqual(JSON.parse(JSON.stringify(validateApiCallPayload(method, {}).params)), {});
    assert.deepEqual(JSON.parse(JSON.stringify(validateApiCallPayload(method, undefined).params)), {});
    assert.throws(() => validateApiCallPayload(method, { force: true }),
      /Invalid API params for method: .*unexpected field "force"/);
  }
});

test('backend setup IPC validates exact backend and retry identity before forwarding', () => {
  const token = '2e038924-e0e3-4266-95ef-f7a02997b7b6';
  for (const backend of ['python_conversion', 'llama_cpp', 'nvfp4', 'sherry']) {
    for (const params of [{backend}, {backend, expected_previous_operation_id:null}, {backend, expected_previous_operation_id:token}]) {
      const decoded = validateApiCallPayload('start_backend_setup', params);
      assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
      assert.notEqual(decoded.params, params);
      assert.ok(Object.isFrozen(decoded.params));
    }
    assert.equal(validateApiCallPayload('get_backend_setup', {backend}).params.backend, backend);
    assert.throws(() => validateApiCallPayload('get_backend_setup', {backend, expected_previous_operation_id:token}));
  }
  for (const method of ['start_backend_setup', 'get_backend_setup']) {
    for (const params of [undefined, null, {}, [], {backend:null}, {backend:42}, {backend:'LlamaCpp'}, {backend:'unknown'}, {backend:'llama_cpp', force:true}]) {
      assert.throws(() => validateApiCallPayload(method, params), /Invalid API params/);
    }
  }
  for (const params of [
    {backend:'llama_cpp', expectedPreviousOperationId:token},
    ...['', token.toUpperCase(), `${token}\n`, 42, false].map(expected_previous_operation_id => ({backend:'llama_cpp', expected_previous_operation_id})),
  ]) assert.throws(() => validateApiCallPayload('start_backend_setup', params), /Invalid API params/);
});

test('partial recovery admits model tickets and rejects retired recovery requests', () => {
  const params = { modelId: 'llm/example', recoveryToken: `v1:${'a'.repeat(64)}` };
  const decoded = validateApiCallPayload('resume_partial_download', params);
  assert.equal(decoded.method, 'resume_partial_download');
  assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
  assert.throws(() => validateApiCallPayload('resume_partial_download', {
    repo_id: 'org/example', dest_dir: '/models/example',
  }));
  for (const method of ['recover_download', 'list_interrupted_downloads']) {
    assert.throws(() => validateApiCallPayload(method, {}), /Unknown API method/);
  }
});

for (const method of [
  'pause_model_download',
  'resume_model_download',
  'cancel_model_download',
]) {
  test(`${method} IPC validates download IDs without changing valid values`, () => {
    for (const download_id of [
      'download-123',
      ' \t download λ \n ',
      'a'.repeat(4096),
      'λ'.repeat(2048),
      '😀'.repeat(1024),
    ]) {
      const params = { download_id };
      const decoded = validateApiCallPayload(method, params);
      assert.equal(decoded.method, method);
      assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
      assert.equal(decoded.params.download_id, download_id);
      assert.notEqual(decoded.params, params);
      assert.ok(Object.isFrozen(decoded.params));
    }

    for (const params of [
      undefined,
      null,
      {},
      [],
      true,
      42,
      'download-123',
      { download_id: '' },
      { download_id: ' ' },
      { download_id: '\t\n\r' },
      { download_id: '\u00a0\u2003' },
      { download_id: 'a'.repeat(4097) },
      { download_id: 'λ'.repeat(2049) },
      { download_id: '😀'.repeat(1025) },
      { download_id: undefined },
      { download_id: null },
      { download_id: true },
      { download_id: 42 },
      { download_id: [] },
      { download_id: {} },
      { download_id: 'download-123', extra: true },
      { downloadId: 'download-123' },
    ]) {
      assert.throws(() => validateApiCallPayload(method, params), /Invalid API params/);
    }
  });
}

test('validateApiCallPayload rejects unknown methods and non-record params', () => {
  const plain = (value) => JSON.parse(JSON.stringify(value));
  assert.deepEqual(plain(validateApiCallPayload('get_disk_space', undefined)), {
    method: 'get_disk_space',
    params: {},
  });
  assert.deepEqual(plain(validateApiCallPayload('get_installed_versions', { app_id: 'llama-cpp' })), {
    method: 'get_installed_versions',
    params: { app_id: 'llama-cpp' },
  });

  assert.throws(
    () => validateApiCallPayload('unknown_method', {}),
    /Unknown API method/
  );
  for (const params of [[], 'disk', 42, true]) {
    assert.throws(() => validateApiCallPayload('get_disk_space', params), /Invalid API params for method: get_disk_space/);
  }
  assert.throws(
    () => validateApiCallPayload('get_disk_space', { injected: true }),
    /Invalid API params for method: get_disk_space: .*unexpected field "injected"/
  );
});

test('default selection IPC uses the generated request contract', () => {
  for (const appKey of ['app_id', 'appId']) {
    for (const appId of ['', ' runtime λ ']) {
      for (const params of [
        { [appKey]: appId },
        { [appKey]: appId, tag: null },
        { [appKey]: appId, tag: '' },
        { [appKey]: appId, tag: ' \n\t ' },
        { [appKey]: appId, tag: ' vλ.1 ' },
      ]) {
        const decoded = validateApiCallPayload('set_default_version', params);
        assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
        assert.notEqual(decoded.params, params);
        assert.ok(Object.isFrozen(decoded.params));
      }
    }
  }

  for (const params of [
    undefined,
    null,
    {},
    [],
    true,
    42,
    'runtime',
    { tag: 'v1' },
    { app_id: null },
    { app_id: 42 },
    { app_id: 'runtime', tag: true },
    { app_id: 'runtime', tag: 42 },
    { app_id: 'runtime', tag: [] },
    { app_id: 'runtime', tag: {} },
    { app_id: 'runtime', extra: true },
    { app_id: 'a', appId: 'a' },
  ]) {
    assert.throws(
      () => validateApiCallPayload('set_default_version', params),
      /Invalid API params/
    );
  }
});

test('installation-start IPC uses the generated request contract', () => {
  for (const appKey of ['app_id', 'appId']) {
    for (const value of ['', ' \n\t ', ' runtime λ ']) {
      const params = { [appKey]: value, tag: value };
      const decoded = validateApiCallPayload('install_version', params);
      assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
      assert.notEqual(decoded.params, params);
      assert.ok(Object.isFrozen(decoded.params));
    }
    for (const previewKey of ['preview_id', 'previewId']) {
      const params = { [appKey]: 'torch', tag: 'v2.10.0', [previewKey]: 'a'.repeat(48) };
      const decoded = validateApiCallPayload('install_version', params);
      assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
      assert.ok(Object.isFrozen(decoded.params));
    }
  }
  for (const params of [undefined, null, {}, [], true, 42, 'runtime', { tag: 'v1' },
    { app_id: 'runtime' }, { app_id: null, tag: 'v1' }, { app_id: 42, tag: 'v1' },
    { app_id: 'runtime', tag: null }, { app_id: 'runtime', tag: true },
    { app_id: 'runtime', tag: [] }, { app_id: 'runtime', tag: {} },
    { app_id: 'runtime', tag: 'v1', extra: true },
    { app_id: 'a', appId: 'a', tag: 'v1' },
    { app_id: 'torch', tag: 'v2.10.0', preview_id: 'a', previewId: 'a' },
    { app_id: 'torch', tag: 'v2.10.0', previewId: 42 }]) {
    assert.throws(() => validateApiCallPayload('install_version', params), /Invalid API params/);
  }
});

test('runtime process-control IPC uses the generated empty request contract', () => {
  for (const method of ['launch_torch', 'stop_torch']) {
    for (const params of [undefined, {}]) {
      const decoded = validateApiCallPayload(method, params);
      assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), {});
      assert.ok(Object.isFrozen(decoded.params));
    }
    for (const params of [null, [], true, 42, 'runtime',
      { extra: true }, { app_id: 'llama-cpp' }]) {
      assert.throws(() => validateApiCallPayload(method, params), /Invalid API params/);
    }
  }
});

test('runtime switching IPC uses the generated request contract', () => {
  for (const appKey of ['app_id', 'appId']) {
    for (const value of ['', ' \n\t ', ' runtime λ ']) {
      const params = { [appKey]: value, tag: value };
      const decoded = validateApiCallPayload('switch_version', params);
      assert.deepEqual(JSON.parse(JSON.stringify(decoded.params)), params);
      assert.notEqual(decoded.params, params);
      assert.ok(Object.isFrozen(decoded.params));
    }
  }
  for (const params of [undefined, null, {}, [], true, 42, 'runtime',
    { tag: 'v1' }, { app_id: null, tag: 'v1' }, { app_id: 42, tag: 'v1' },
    { app_id: 'runtime' }, { app_id: 'runtime', tag: null },
    { app_id: 'runtime', tag: true }, { app_id: 'runtime', tag: [] },
    { app_id: 'runtime', tag: {} }, { app_id: 'runtime', tag: 'v1', extra: true },
    { app_id: 'a', appId: 'a', tag: 'v1' }]) {
    assert.throws(() => validateApiCallPayload('switch_version', params), /Invalid API params/);
  }
});

test('validateApiCallPayload enforces method request schemas', () => {
  const plain = (value) => JSON.parse(JSON.stringify(value));
  const request = {
    model_id: 'models/example',
    config: {
      provider: 'llama_cpp',
      profile_id: 'llama-cpp-default',
      device_mode: 'auto',
    },
  };
  for (const method of ['validate_model_serving_config', 'serve_model']) {
    assert.deepEqual(plain(validateApiCallPayload(method, { request })), { method, params: { request } });
    // Rust's ModelServingConfig has no default placement.
    const { device_mode: _omitted, ...withoutPlacement } = request.config;
    assert.throws(
      () => validateApiCallPayload(method, { request: { ...request, config: withoutPlacement } }),
      new RegExp(`Invalid API params for method: ${method}.*device_mode`)
    );
  }

  assert.throws(
    () => validateApiCallPayload('get_installed_versions', { app_id: 42 }),
    /Invalid API params for method: get_installed_versions/
  );
  assert.throws(
    () => validateApiCallPayload('get_installed_versions', { app_id: null }),
    /Invalid API params for method: get_installed_versions/
  );
  assert.throws(
    () => validateApiCallPayload('get_installed_versions', {
      app_id: 'llama-cpp',
      extra: true,
    }),
    /Invalid API params for method: get_installed_versions/
  );
});

test('sanitizeOpenDialogOptions keeps only allowed dialog fields', () => {
  const options = sanitizeOpenDialogOptions({
    title: 'Pick a model',
    defaultPath: '/models',
    buttonLabel: 'Choose',
    message: 'Select a model file.',
    securityScopedBookmarks: true,
    properties: ['openFile', 'multiSelections', 'createDirectory', 'badProperty'],
    filters: [
      { name: 'Models', extensions: ['gguf', 'safetensors', 42] },
      { name: 'Empty', extensions: [] },
      { name: 123, extensions: ['zip'] },
    ],
  });

  assert.deepEqual(options, {
    title: 'Pick a model',
    defaultPath: '/models',
    buttonLabel: 'Choose',
    message: 'Select a model file.',
    properties: ['openFile', 'multiSelections', 'createDirectory'],
    filters: [
      { name: 'Models', extensions: ['gguf', 'safetensors'] },
    ],
  });
});

test('validateExternalUrl accepts only http and https URLs', () => {
  assert.equal(validateExternalUrl('https://example.com/path'), 'https://example.com/path');
  assert.throws(() => validateExternalUrl('file:///tmp/model.gguf'), /Only http\/https/);
  assert.throws(() => validateExternalUrl('javascript:alert(1)'), /Only http\/https/);
  assert.throws(() => validateExternalUrl(42), /Invalid URL payload/);
});


test('mutating model and credential requests use the Rust-exported request contracts', () => {
  const plain = (value) => JSON.parse(JSON.stringify(value));
  const secret = 'hf_synthetic-secret-token';
  assert.deepEqual(plain(validateApiCallPayload('set_hf_token', { token: secret }).params), { token: secret });
  for (const method of ['set_hf_token', 'set_github_token']) {
    assert.deepEqual(plain(validateApiCallPayload(method, { token: secret }).params), { token: secret });
    for (const params of [undefined, {}, { token: '' }, { token: '   ' }, { token: 7 }, { token: secret, extra: true }]) {
      assert.throws(() => validateApiCallPayload(method, params), (error) => {
        assert.match(error.message, new RegExp(`^Invalid API params for method: ${method}`));
        assert.ok(!error.message.includes('synthetic-secret'), 'rejections never echo the token');
        return true;
      });
    }
  }

  for (const method of ['delete_model_with_cascade', 'finish_retained_import']) {
    assert.deepEqual(plain(validateApiCallPayload(method, { model_id: 'llm/org/model' }).params), { model_id: 'llm/org/model' });
    for (const params of [{}, { model_id: '' }, { model_id: ' ' }, { model_id: ['x'] }, { model_id: 'x', cascade: true }]) {
      assert.throws(() => validateApiCallPayload(method, params), new RegExp(`Invalid API params for method: ${method}`));
    }
  }

  // Library volumes: exact, closed requests; blank identities never reach the backend.
  assert.deepEqual(plain(validateApiCallPayload('move_model_to_volume', { model_id: 'llm/org/model', volume_id: 'primary' }).params),
    { model_id: 'llm/org/model', volume_id: 'primary' });
  for (const [method, params] of [
    ['list_library_volumes', { extra: true }],
    ['register_library_volume', {}],
    ['register_library_volume', { path: ' ' }],
    ['register_library_volume', { path: '/a', extra: 1 }],
    ['unregister_library_volume', { volume_id: '' }],
    ['check_library_volume', { path: '' }],
    ['move_model_to_volume', { model_id: 'llm/org/model' }],
    ['move_model_to_volume', { model_id: ' ', volume_id: 'v' }],
    ['cancel_model_move', {}],
    ['check_unfinished_change', { model_id: ' ' }],
    ['forget_library_volume', { confirmation: 'c' }],
    ['forget_library_volume', { volume_id: 'v', confirmation: ' ' }],
    ['choose_library_volume_records', { volume_id: 'v', keep: 'newest' }],
    ['find_library_volumes', { path: '/media' }],
    ['open_found_library_volume', { found_id: ' ' }],
    ['dismiss_found_library_volume', { dismissed: true }],
  ]) {
    assert.throws(() => validateApiCallPayload(method, params), new RegExp(`Invalid API params for method: ${method}`));
  }

  const spec = { path: '/models/a.gguf', family: 'llama', official_name: 'A', tags: ['chat'], security_acknowledged: true };
  assert.deepEqual(plain(validateApiCallPayload('import_batch', { imports: [{ ...spec, repo_id: undefined }] }).params),
    { imports: [spec] });
  for (const params of [{}, { imports: {} }, { imports: [{ family: 'llama' }] }, { imports: [{ ...spec, tags: 'chat' }] },
    { imports: [spec], extra: true }]) {
    assert.throws(() => validateApiCallPayload('import_batch', params), /Invalid API params for method: import_batch/);
  }
});
