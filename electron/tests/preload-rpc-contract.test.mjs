import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { runInNewContext } from 'node:vm';
import { RPC_METHOD_REGISTRY } from '../dist/rpc-method-registry.js';
import { validateApiCallPayload } from '../dist/ipc-validation.js';
import { decodeS3ImportRpcResult } from '../dist/s3-import-rpc.js';

const DEFERRED_UNREGISTERED_PRELOAD_METHODS = [];

test('compiled preload traverses actual retry and inspection receiving boundaries', async () => {
  const harness=loadCompiledPreload();
  const id='c3f7d104-1234-4321-abcd-aaaaaaaaaaaa';
  const seen=[];
  harness.respondWith((channel,method,params)=>{
    assert.equal(channel,'api:call');
    const payload=validateApiCallPayload(method,params);
    seen.push(toPlainValue(payload));
    const response=method==='get_s3_transfer_retry'
      ? {status:'ready',operation_id:id,authentication_required:true}
      : method==='inspect_persisted_s3_imports' ? {status:'complete',imports:[]}
        : {status:'running',operation_id:id,progress:{phase:'pending',downloaded_for_current_file:'0'}};
    return decodeS3ImportRpcResult(method,response);
  });
  assert.equal((await harness.api.get_s3_transfer_retry(id)).status,'ready');
  const credentials={access_key_id:'fixture-fresh-key',secret_access_key:'fixture-fresh-secret',session_token:null};
  assert.equal((await harness.api.retry_s3_model_transfer({operation_id:id,credentials})).status,'running');
  assert.equal((await harness.api.inspect_persisted_s3_imports()).status,'complete');
  assert.deepEqual(seen,[{method:'get_s3_transfer_retry',params:{operation_id:id}},
    {method:'retry_s3_model_transfer',params:{operation_id:id,credentials}},
    {method:'inspect_persisted_s3_imports',params:{}}]);
  assert.throws(()=>harness.api.retry_s3_model_transfer({operation_id:id,credentials,endpoint:'https://replacement.invalid'}));
  assert.equal(seen.length,3);
});

test('compiled preload uses the distinct one-request authenticated S3 command with optional token', async () => {
  const harness = loadCompiledPreload();
  const source = { operation_id: 'c3f7d104-1234-4321-abcd-aaaaaaaaaaaa', endpoint: 'https://source.invalid',
    region: 'fixture-region', bucket: 'fixture-bucket', addressing: 'path', key: 'models/weights.gguf',
    version_id: 'desktop-v1', filename: 'weights.gguf', sha256: 'a'.repeat(64), family: 'fixture', official_name: 'Fixture' };
  for (const session_token of [null, 'synthetic-preload-token']) {
    const request = { source, credentials: { access_key_id: 'synthetic-preload-key', secret_access_key: 'synthetic-preload-secret', session_token } };
    harness.respondWith({ status: 'running', operation_id: source.operation_id, progress: { phase: 'selecting', downloaded_for_current_file: '0' } });
    await harness.api.start_authenticated_s3_model_import(request);
    assert.equal(harness.invocations.at(-1)?.[1], 'start_authenticated_s3_model_import');
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), request);
    const before = harness.invocations.length;
    assert.throws(() => harness.api.start_authenticated_s3_model_import({ ...request, credentials: { ...request.credentials, profile: 'synthetic-preload-secret' } }),
      error => !String(error).includes('synthetic-preload-secret'));
    assert.equal(harness.invocations.length, before);
  }
});

test('compiled preload forwards exact anonymous S3 pins and runtime-decodes observations', async () => {
  const harness = loadCompiledPreload();
  const id = 'c3f7d104-1234-4321-abcd-aaaaaaaaaaaa';
  const request = { operation_id: id, endpoint: 'https://source.invalid', region: 'fixture-region',
    bucket: 'fixture-bucket', addressing: 'path', key: 'models/exact object.gguf',
    version_id: 'exact+version/id', filename: 'weights.gguf', sha256: 'a'.repeat(64),
    family: 'fixture', official_name: 'Fixture GGUF' };
  const running = { status: 'running', operation_id: id,
    progress: { phase: 'acquiring', downloaded_for_current_file: '18446744073709551615' } };
  harness.respondWith(running);
  assert.deepEqual(toPlainValue(await harness.api.start_s3_model_import(request)), running);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), request);
  harness.respondWith({ status: 'idle' });
  assert.deepEqual(toPlainValue(await harness.api.get_s3_model_import()), { status: 'idle' });
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { operation_id: null });
  harness.respondWith({ accepted: true, outcome: running });
  assert.deepEqual(toPlainValue(await harness.api.cancel_s3_model_import(id)), { accepted: true, outcome: running });
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { operation_id: id });
  const count = harness.invocations.length;
  assert.throws(() => harness.api.start_s3_model_import({ ...request, credentials: 'synthetic-secret' }),
    error => error.name === 'DesktopContractError' && !error.message.includes('synthetic-secret'));
  assert.equal(harness.invocations.length, count);
  for (const method of ['start_s3_model_import', 'get_s3_model_import']) {
    harness.respondWith({ ...running, credentials: 'synthetic-secret' });
    await assert.rejects(method === 'start_s3_model_import'
      ? harness.api[method](request) : harness.api[method](id),
    error => error.name === 'DesktopContractError' && !error.message.includes('synthetic-secret'));
  }
});

test('Torch runtime options require verified records and an offered default adapter', async () => {
  const harness = loadCompiledPreload();
  const options = {
    builds: ['cpu'], defaultBuild: 'auto', pythons: [{ id: 'python3.12', label: 'Python 3.12' }],
    adapters: ['none', 'flux2'], defaultAdapter: 'flux2',
    modalities: ['text', 'image', 'audio'], extras: ['flux2'],
    verified: [{
      tag: 'v2.9.1', build: 'cu130', python: 'python3.12', adapters: ['flux2'], extras: [], verifiedOn: '2026-09-23',
      scope: 'Adapter imports passed.', sourceCommit: '5d373bf8', packages: [{ name: 'diffusers', version: '0.37.0' }],
    }],
    adapterRequirements: [{ adapter: 'flux2', tag: 'v2.9.1', build: 'cu130', python: 'python3.12' }],
    installed: [{
      tag: 'v2.10.0', build: 'cpu', python: 'python3.12', adapter: 'none', extras: [], qualification: 'unverified',
      capabilities: [
        { name: 'text', status: 'available', reason: null },
        { name: 'audio', status: 'unavailable', reason: 'No compatible binary wheel for soxr' },
        { name: 'cohere_asr', status: 'unknown', reason: 'Probed before modality probing' },
      ],
    }],
  };
  for (const valid of [options, { ...options, adapters: ['none'], defaultAdapter: 'none', extras: [], verified: [], adapterRequirements: [], installed: [] }]) {
    harness.respondWith(valid);
    assert.deepEqual(toPlainValue(await harness.api.get_torch_runtime_options()), valid);
  }
  for (const invalid of [
    { ...options, verified: undefined },
    { ...options, adapterRequirements: undefined },
    { ...options, adapterRequirements: [{ adapter: 'flux2', tag: 'v2.9.1', build: 'cu130' }] },
    { ...options, verified: [{ ...options.verified[0], packages: [{ name: 'diffusers' }] }] },
    { ...options, defaultAdapter: undefined },
    { ...options, defaultAdapter: 'bundled' },
    { ...options, adapters: ['none'], defaultAdapter: 'flux2' },
    { ...options, defaultBuild: undefined },
    { ...options, installed: [{ tag: 'v2.10.0', build: null, python: null, adapter: null, extras: null, capabilities: [], qualification: 'unknown' }] },
    { ...options, installed: [{ ...options.installed[0], capabilities: [{ name: 'text', status: 'maybe', reason: null }] }] },
    { ...options, installed: [{ ...options.installed[0], capabilities: undefined }] },
    { ...options, modalities: undefined },
    { ...options, extras: undefined },
    { ...options, verified: [{ ...options.verified[0], extras: undefined }] },
    { ...options, extra: true },
  ]) {
    harness.respondWith(invalid);
    await assert.rejects(harness.api.get_torch_runtime_options(), {
      name: 'DesktopContractError', status: 'invalid',
    });
  }
});

test('runtime provider discovery sends no parameters and rejects malformed descriptors', async () => {
  const harness = loadCompiledPreload();
  const onnx = {
    provider: 'onnx_runtime', display_name: 'ONNX Runtime', description: 'ONNX embeddings',
    engine_image: 'onnx-runtime-icon.svg',
    provider_mode_labels: [{ provider_mode: 'onnx_serve', label: 'Serve' }],
    app_id: 'onnx-runtime', version_managed: true,
    provider_modes: ['onnx_serve'], device_modes: ['auto', 'cpu', 'gpu'],
    default_device_mode: 'auto', default_device_mode_reason: 'declared order',
    supports_managed_profiles: true, supports_external_profiles: false,
    artifact_formats: ['onnx'], serving_tasks: ['embedding', 'reranking'], launch_on_serve_modes: [],
    request_controls: [{ provider_mode: 'onnx_serve', controls: [] }],
    preset_parallel_requests: [],
  };
  // No engine image: the desktop draws a monogram.
  const { engine_image: _image, ...imageless } = onnx;
  const llama = {
    ...imageless, provider: 'llama_cpp', display_name: 'llama.cpp', app_id: 'llama-cpp',
    provider_mode_labels: [{ provider_mode: 'llama_cpp_router', label: 'Router' }],
    provider_modes: ['llama_cpp_router'],
    artifact_formats: ['gguf'], request_controls: [{ provider_mode: 'llama_cpp_router', controls: ['context_size'] }],
    preset_parallel_requests: [{
      provider_mode: 'llama_cpp_router', scope: 'preset', default_slots: 4, maximum: null,
      description: 'Requests the router serves at once for each model.',
    }],
  };
  const valid = { success: true, providers: [onnx, llama] };
  harness.respondWith(valid);
  assert.deepEqual(toPlainValue(await harness.api.get_runtime_providers()), valid);
  assert.equal(harness.invocations.at(-1)?.[1], 'get_runtime_providers');
  for (const invalid of [
    { ...valid, providers: [{ ...onnx, app_id: undefined }] },
    { ...valid, providers: [{ ...onnx, display_name: undefined }] },
    { ...valid, providers: [{ ...onnx, engine_image: 7 }] },
    { ...valid, providers: [{ ...onnx, provider_mode_labels: [{ provider_mode: 'onnx_serve' }] }] },
    { ...valid, providers: [{ ...onnx, provider_mode_labels: [{ provider_mode: 'warp', label: 'Warp' }] }] },
    { ...valid, providers: [{ ...onnx, device_modes: ['quantum'] }] },
    { ...valid, providers: [{ ...onnx, artifact_formats: ['pickle'] }] },
    { ...valid, providers: [{ ...onnx, request_controls: [{ provider_mode: 'onnx_serve', controls: ['warp'] }] }] },
    { ...valid, providers: [{ ...llama, preset_parallel_requests: [{ ...llama.preset_parallel_requests[0], scope: 'always' }] }] },
    { ...valid, success: false },
  ]) {
    harness.respondWith(invalid);
    await assert.rejects(harness.api.get_runtime_providers(), {
      name: 'DesktopContractError', status: 'invalid',
    });
  }
});

test('runtime installs decode the backend list and reject malformed ones', async () => {
  const harness = loadCompiledPreload();
  const valid = {
    success: true,
    installs: [{ app_id: 'torch', tag: '2.11.0', progress: null }],
    failures: [{ app_id: 'llama-cpp', tag: 'b2', started_at: '2026-12-22T10:00:00+00:00', error: 'refused' }],
  };
  harness.respondWith(valid);
  assert.deepEqual(toPlainValue(await harness.api.list_runtime_installs()), valid);
  assert.equal(harness.invocations.at(-1)?.[1], 'list_runtime_installs');
  for (const invalid of [
    { ...valid, installs: [{ app_id: 'torch', progress: null }] },
    { ...valid, installs: [{ app_id: 7, tag: '2.11.0', progress: null }] },
    { ...valid, installs: 'none' },
    { ...valid, failures: [{ app_id: 'llama-cpp', tag: 'b2', error: 'refused' }] },
    { success: true, installs: [] },
    { ...valid, success: false },
  ]) {
    harness.respondWith(invalid);
    await assert.rejects(harness.api.list_runtime_installs(), {
      name: 'DesktopContractError', status: 'invalid',
    });
  }
});

test('runtime install failure dismissal sends the attempt and reports a reason when nothing is cleared', async () => {
  const harness = loadCompiledPreload();
  const notKept = { success: true, dismissed: false, reason: 'llama.cpp keeps no failed install that started at x' };
  harness.respondWith(notKept);
  assert.deepEqual(
    toPlainValue(await harness.api.dismiss_runtime_install_failure('llama-cpp', '2026-12-22T10:00:00+00:00')),
    notKept
  );
  assert.equal(harness.invocations.at(-1)?.[1], 'dismiss_runtime_install_failure');
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), {
    app_id: 'llama-cpp', started_at: '2026-12-22T10:00:00+00:00',
  });
  for (const invalid of [{ success: true }, { success: true, dismissed: 1 }, { ...notKept, extra: true }]) {
    harness.respondWith(invalid);
    await assert.rejects(harness.api.dismiss_runtime_install_failure('llama-cpp', 'x'), {
      name: 'DesktopContractError', status: 'invalid',
    });
  }
});

test('model run options send the model id and reject malformed verdicts', async () => {
  const harness = loadCompiledPreload();
  const valid = {
    success: true,
    options: {
      model_id: 'llm/qwen', trained_context_tokens: 32768,
      estimate: { bytes: 1024, basis: 'package_size_without_context' },
      memory: { ram_free_bytes: 4096, ram_total_bytes: 8192, vram_free_bytes: null, vram_total_bytes: null },
      providers: [{
        provider: 'llama_cpp', runnable: true, refusal: null,
        placements: [{ device_mode: 'cpu', vram_bytes: 0, ram_bytes: 1536, context_bytes: 512, fit: 'fits' }],
        parallel_requests: {
          scope: 'per_run', slots: 2, source: 'request', default_slots: 4, maximum: null,
          context_sharing: 'per_request', context_per_request: 4096, kv_cache_tokens: 8192,
          description: 'llama.cpp serves 2 at once.',
        },
      }],
    },
  };
  harness.respondWith(valid);
  assert.deepEqual(toPlainValue(await harness.api.get_model_run_options('llm/qwen')), valid);
  assert.equal(harness.invocations.at(-1)?.[1], 'get_model_run_options');
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { model_id: 'llm/qwen' });
  // The task the engines were matched on is optional, so replies from
  // backends that predate it still decode.
  const withTask = { ...valid, options: { ...valid.options, serving_task: {
    state: 'known', tasks: ['chat', 'completion'], category: 'llm', declared_task: 'text-generation',
    reason: 'llm models (text-generation) need an engine that serves chat or completion',
  } } };
  harness.respondWith(withTask);
  assert.deepEqual(toPlainValue(await harness.api.get_model_run_options('llm/qwen')), withTask);
  harness.respondWith({ ...withTask, options: { ...withTask.options, serving_task: { ...withTask.options.serving_task, state: 'maybe' } } });
  await assert.rejects(harness.api.get_model_run_options('llm/qwen'), {
    name: 'DesktopContractError', status: 'invalid',
  });
  // A draft run travels with the model id.
  const draft = { profile_id: 'llama-gpu', device_mode: 'gpu', context_size: 4096, parallel_requests: 2 };
  harness.respondWith(valid);
  await harness.api.get_model_run_options('llm/qwen', draft);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { ...draft, model_id: 'llm/qwen' });
  await assert.rejects(async () => harness.api.get_model_run_options('llm/qwen', { parallel_requests: 'two' }), {
    name: 'DesktopContractError', status: 'invalid',
  });
  harness.respondWith({ ...valid, options: { ...valid.options, providers: [{ ...valid.options.providers[0], runnable: 'yes' }] } });
  await assert.rejects(harness.api.get_model_run_options('llm/qwen'), {
    name: 'DesktopContractError', status: 'invalid',
  });
});

test('model parts carry the recipe asked for, and a choice is sent as it is saved', async () => {
  const harness = loadCompiledPreload();
  const parts = {
    success: true,
    parts: {
      model_id: 'diffusion/flux', reason: null,
      files: [{ model_id: null, model_name: 'Flux', file: 'flux.gguf', bytes: 7 }],
      runtimes: [{
        runtime: 'sd-cpp', provider: 'sd_cpp', label: 'stable-diffusion.cpp', state: 'incomplete',
        reason: 'To connect: VAE.', has_recipes: true, recipe: 'flux', connected: null, replaces: null,
        recipes: [{ id: 'flux', name: 'Flux', description: null, confirmed: true, reason: 'Named.' }],
        parts: [{
          slot: 'diffusion_model', label: 'Diffusion model', need: 'required', alternatives: [], note: null,
          connected: null, candidates: [{ file: 0, fit: 'confirmed', reason: 'Its own.' }], proposed: 0, missing: null,
        }],
      }],
    },
  };
  harness.respondWith(parts);
  assert.deepEqual(toPlainValue(await harness.api.get_model_parts('diffusion/flux', { recipe: 'flux', profile_id: undefined })), parts);
  assert.equal(harness.invocations.at(-1)?.[1], 'get_model_parts');
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { model_id: 'diffusion/flux', recipe: 'flux' });
  harness.respondWith({ ...parts, parts: { ...parts.parts, runtimes: [{ ...parts.parts.runtimes[0], state: 'maybe' }] } });
  await assert.rejects(harness.api.get_model_parts('diffusion/flux'), { name: 'DesktopContractError', status: 'invalid' });

  const components = {
    runtime: 'sd-cpp', recipe: 'flux',
    slots: [{ slot: 'diffusion_model', file: 'flux.gguf' }, { slot: 'vae', model_id: 'diffusion/vae', file: 'vae.safetensors' }],
  };
  harness.respondWith({ success: true, components });
  assert.deepEqual(toPlainValue(await harness.api.set_model_components('diffusion/flux', components)), { success: true, components });
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { model_id: 'diffusion/flux', components });
  harness.respondWith({ success: true, cleared: true });
  assert.deepEqual(toPlainValue(await harness.api.clear_model_components('diffusion/flux')), { success: true, cleared: true });
});

test('Torch preview decodes ready and all typed rejection outcomes without reading message wording', async () => {
  const harness = loadCompiledPreload();
  const request = { tag: 'v2.10.0', build: 'cpu', python: 'python3.12', extras: [] };
  const ready = {
    status: 'ready',
    preview: {
      previewId: 'preview-42', ...request, adapter: 'none', expiresInSeconds: 300,
      qualification: 'unverified',
      artifacts: [{ name: 'torch', version: '2.10.0', url: 'https://download.pytorch.org/torch.whl', sha256: 'abc123' }],
    },
  };
  harness.respondWith(ready);
  assert.deepEqual(toPlainValue(await harness.api.preview_torch_runtime(request)), ready);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), request);
  const qualified = { status: 'ready', preview: { ...ready.preview, qualification: 'qualified' } };
  harness.respondWith(qualified);
  assert.deepEqual(toPlainValue(await harness.api.preview_torch_runtime(request)), qualified);

  for (const [reason, message] of [
    ['unsupported', 'Network inconclusive: wording cannot change the reason'],
    ['validation_failed', 'Unsupported combination: wording cannot change the reason'],
    ['network_inconclusive', 'Resolved wheel report failed validation: wording cannot change the reason'],
    ['inconclusive', 'Any diagnostic wording is allowed'],
  ]) {
    const rejected = { status: 'rejected', reason, message };
    harness.respondWith(rejected);
    assert.deepEqual(toPlainValue(await harness.api.preview_torch_runtime(request)), rejected);
  }
  const hostDriver = {
    status: 'rejected',
    reason: 'host_driver',
    message: 'The Torch cu130 build needs an NVIDIA driver that supports CUDA 13, but no NVIDIA driver is installed.',
    hostDriver: {
      vendor: 'nvidia', state: 'missing', build: 'cu130', requiredCuda: '13', driverCuda: null,
      downloadUrl: 'https://www.nvidia.com/en-us/drivers/',
    },
  };
  harness.respondWith(hostDriver);
  assert.deepEqual(toPlainValue(await harness.api.preview_torch_runtime(request)), hostDriver);

  for (const malformed of [
    null,
    { status: 'rejected', reason: 'unknown', message: 'unsupported' },
    { status: 'rejected', reason: 'unsupported', message: 42 },
    { status: 'rejected', reason: 'unsupported', message: 'no wheel', preview: ready.preview },
    { status: 'rejected', reason: 'unsupported', message: 'no wheel', extra: true },
    { status: 'rejected', reason: 'host_driver', message: 'no driver', hostDriver: { vendor: 'nvidia' } },
    { status: 'resolved', preview: ready.preview },
    { status: 'ready', preview: { ...ready.preview, artifacts: [], extra: true } },
    { status: 'ready', preview: { ...ready.preview, qualification: 'unexpected-value' } },
    { status: 'ready', preview: { ...ready.preview, expiresInSeconds: '300' } },
  ]) {
    harness.respondWith(malformed);
    await assert.rejects(harness.api.preview_torch_runtime(request), { name: 'DesktopContractError' });
  }
  assert.equal(harness.invocations.filter(invocation => invocation[1] === 'preview_torch_runtime').length, 17);
});

test('installation start validates exact requests and discriminated outcomes without retry', async () => {
  const harness = loadCompiledPreload();
  for (const tag of [null, false, 42, [], {}]) {
    const before = harness.invocations.length;
    assert.throws(() => harness.api.install_version(tag, 'llama-cpp'), { name: 'DesktopContractError' });
    assert.equal(harness.invocations.length, before);
  }
  for (const [tag, response] of [
    [' exact λ ', { success: true, message: 'Installation of  exact λ  started' }],
    ['', { success: false, error: 'Version manager not initialized for app: llama-cpp' }],
  ]) {
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.install_version(tag, 'llama-cpp')), response);
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), { tag, app_id: 'llama-cpp' });
  }
  for (const response of [null, true, false, {}, { success: true }, { success: false },
    { success: true, error: 'wrong branch' }, { success: false, message: 'wrong branch' },
    { success: 'true', message: 'started' }, { success: true, message: 42 },
    { success: false, error: 42 }, { success: true, message: 'started', result: true }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.install_version('v1', 'llama-cpp'), { name: 'DesktopContractError' });
  }
  assert.equal(harness.invocations.filter(invocation => invocation[1] === 'install_version').length, 14);
});

test('default selection validates nullable requests and exact confirmations without retry', async () => {
  const harness = loadCompiledPreload();
  for (const tag of [false, 42, [], {}]) {
    const before = harness.invocations.length;
    assert.throws(() => harness.api.set_default_version(tag, 'llama-cpp'), { name: 'DesktopContractError' });
    assert.equal(harness.invocations.length, before);
  }
  for (const [args, expectedParams] of [
    [[undefined, 'llama-cpp'], { app_id: 'llama-cpp' }],
    [[null, 'llama-cpp'], { tag: null, app_id: 'llama-cpp' }],
    [[' exact λ ', 'llama-cpp'], { tag: ' exact λ ', app_id: 'llama-cpp' }],
  ]) {
    harness.respondWith({ success: true });
    assert.deepEqual(toPlainValue(await harness.api.set_default_version(...args)), { success: true });
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), expectedParams);
  }
  for (const response of [null, true, false, {}, { success: null }, { success: 'true' },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.set_default_version(null, 'llama-cpp'), { name: 'DesktopContractError' });
  }
  harness.respondWith({ success: false });
  assert.deepEqual(toPlainValue(await harness.api.set_default_version(null, 'llama-cpp')), { success: false });
  assert.equal(harness.invocations.filter(invocation => invocation[1] === 'set_default_version').length, 12);
});

test('runtime switching rejects malformed confirmation without retry', async () => {
  const harness = loadCompiledPreload();
  for (const [tag, appId] of [[null, 'llama-cpp'], ['v1', undefined], ['v1', null],
    [42, 'llama-cpp'], ['v1', 42]]) {
    const before = harness.invocations.length;
    assert.throws(() => harness.api.switch_version(tag, appId), { name: 'DesktopContractError' });
    assert.equal(harness.invocations.length, before);
  }
  for (const response of [null, true, false, {}, { success: null }, { success: 'true' },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.switch_version('v1.2.3', 'llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const success of [true, false]) {
    const response = { success };
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.switch_version('v1.2.3', 'llama-cpp')), response);
  }
  assert.equal(harness.invocations.filter(invocation => invocation[1] === 'switch_version').length, 10);
});

test('direct runtime launches decode exact outcomes without retry', async () => {
  const harness = loadCompiledPreload();
  for (const method of ['launch_torch']) {
    for (const response of [
      { success: true },
      { success: true, log_path: ' fixture/λ.log ', ready: false },
      { success: false, error: ' exact λ error ', log_path: '', ready: false },
    ]) {
      harness.respondWith(response);
      assert.deepEqual(toPlainValue(await harness.api[method]()), response);
      assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), {});
    }
    for (const response of [null, true, false, {}, { success: true, error: null },
      { success: true, log_path: null }, { success: true, ready: null },
      { success: 'true' }, { success: true, extra: true }]) {
      harness.respondWith(response);
      await assert.rejects(harness.api[method](), { name: 'DesktopContractError' });
    }
    harness.respondWith(() => { throw new Error('runtime launch transport unavailable'); });
    await assert.rejects(harness.api[method](), /runtime launch transport unavailable/);
    assert.equal(harness.invocations.filter(invocation => invocation[1] === method).length, 13);
  }
});

test('direct and composed runtime stops decode exact outcomes without retry', async () => {
  const harness = loadCompiledPreload();
  for (const method of ['stop_torch']) {
    for (const success of [true, false]) {
      const response = { success };
      harness.respondWith(response);
      assert.deepEqual(toPlainValue(await harness.api[method]()), response);
      assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]), {});
    }
    for (const response of [null, true, false, {}, { success: null },
      { success: 'true' }, { success: true, error: 'invented' }]) {
      harness.respondWith(response);
      await assert.rejects(harness.api[method](), { name: 'DesktopContractError' });
    }
    harness.respondWith(() => { throw new Error('runtime stop transport unavailable'); });
    await assert.rejects(harness.api[method](), /runtime stop transport unavailable/);
    assert.equal(harness.invocations.filter(invocation => invocation[1] === method).length, 10);
  }

});

test('runtime removal rejects malformed confirmation without retry', async () => {
  const harness = loadCompiledPreload();
  for (const response of [null, true, false, {}, { success: null }, { success: 'true' },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.remove_version('v1.2.3', 'llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const success of [true, false]) {
    const response = { success };
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.remove_version('v1.2.3', 'llama-cpp')), response);
  }
  assert.equal(harness.invocations.filter(invocation => invocation[1] === 'remove_version').length, 10);
});

test('installation cancellation rejects malformed confirmation without retry', async () => {
  const harness = loadCompiledPreload();
  for (const response of [null, true, false, {}, { success: null }, { success: 'true' },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.cancel_installation('llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const success of [true, false]) {
    const response = { success };
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.cancel_installation('llama-cpp')), response);
  }
  assert.equal(harness.invocations.filter(invocation => invocation[1] === 'cancel_installation').length, 10);
});

test('installation progress rejects malformed replies and preserves nullable camelCase facts', async () => {
  const harness = loadCompiledPreload();
  const valid = {
    tag: ' vλ.1 ', startedAt: 'started', stage: 'dependencies', stageProgress: 125.5,
    overallProgress: 107.25, currentItem: 'torch', downloadSourceUrl: null,
    downloadActive: false, downloadMeasurementAvailable: true, downloadSpeed: 42.5,
    etaSeconds: 0.5, totalSize: 1024, downloadedBytes: 512, dependencyCount: 2,
    completedDependencies: 1,
    completedItems: [{ name: 'torch', type: 'package', size: null, completedAt: 'done' }],
    error: null, completedAt: null, success: null, logPath: 'runtime/install.log',
  };
  for (const response of [[], {}, { success: true, progress: valid },
    { ...valid, tag: null }, { ...valid, startedAt: null }, { ...valid, stage: null },
    { ...valid, downloadedBytes: null }, { ...valid, completedDependencies: null },
    { ...valid, completedItems: null },
    { ...valid, completedAt: undefined }, { ...valid, stage: 'unknown' },
    { ...valid, totalSize: -1 }, { ...valid, downloadedBytes: Number.MAX_SAFE_INTEGER + 1 },
    { ...valid, completedItems: [{ name: 'torch', type: 'package', size: null }] },
    { ...valid, completed_at: 'old-wire' }, { ...valid, extra: true }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.get_installation_progress('llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const response of [null, valid]) {
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.get_installation_progress('llama-cpp')), response);
  }
});

test('comprehensive version status rejects malformed nested facts before exposure', async () => {
  const harness = loadCompiledPreload();
  const status = {
    installedCount: 1, activeVersion: ' vλ.1 ', defaultVersion: null,
    versions: { ' vλ.1 ': { isActive: true, dependencies: { installed: [' dep ', ' dep '], missing: [] } } },
  };
  for (const response of [null, {}, { success: true, status: null },
    { success: false, status }, { success: true, status, error: 'bad' },
    { success: true, status: { ...status, defaultVersion: undefined } },
    { success: true, status: { ...status, installedCount: -1 } },
    { success: true, status: { ...status, versions: { v1: { isActive: true, dependencies: { installed: ['ok', 42], missing: [] } } } } }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.get_version_status('llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const value of [status, { installedCount: 0, activeVersion: null, defaultVersion: null, versions: {} }]) {
    const response = { success: true, status: value };
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.get_version_status('llama-cpp')), response);
  }
});

test('version info rejects invented metadata and preserves exact producer facts', async () => {
  const harness = loadCompiledPreload();
  const valid = { success: true, info: { tag: ' vλ.1 ', installed: true, size: null } };
  for (const response of [null, {}, { success: true, info: null },
    { success: false, info: valid.info }, { success: true, info: { ...valid.info, tag: 42 } },
    { success: true, info: { ...valid.info, installed: 'true' } },
    { success: true, info: { ...valid.info, size: 0 } },
    { success: true, info: { ...valid.info, path: '/invented' } },
    { ...valid, error: 'contradiction' }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.get_version_info(' vλ.1 ', 'llama-cpp'), { name: 'DesktopContractError' });
  }
  harness.respondWith(valid);
  assert.deepEqual(toPlainValue(await harness.api.get_version_info(' vλ.1 ', 'llama-cpp')), valid);
});

test('selected versions reject malformed values and preserve empty-string absence', async () => {
  const harness = loadCompiledPreload();
  for (const method of ['get_active_version', 'get_default_version']) {
    for (const response of [null, {}, { success: true, version: null },
      { success: true, version: 42 }, { success: true, version: [] },
      { success: false, version: '' }, { success: true, version: '', error: 'bad' }]) {
      harness.respondWith(response);
      await assert.rejects(harness.api[method]('llama-cpp'), { name: 'DesktopContractError' });
    }
    for (const version of ['', ' vλ.1 ']) {
      harness.respondWith({ success: true, version });
      assert.deepEqual(toPlainValue(await harness.api[method]('llama-cpp')), { success: true, version });
    }
  }
});

test('installed versions reject malformed lists and preserve exact tags', async () => {
  const harness = loadCompiledPreload();
  for (const response of [null, [], {}, { success: true, versions: null },
    { success: true, versions: ['valid', 42] }, { success: false, versions: [] },
    { success: true, versions: [], error: 'contradiction' }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.get_installed_versions('llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const versions of [[], [' vλ.1 ', 'v2', 'v2', '']]) {
    harness.respondWith({ success: true, versions });
    assert.deepEqual(toPlainValue(await harness.api.get_installed_versions('llama-cpp')), { success: true, versions });
  }
});

test('GitHub cache status rejects malformed snapshots and preserves null versus omission', async () => {
  const harness = loadCompiledPreload();
  const empty = { has_cache: false, is_valid: false, is_fetching: false };
  for (const response of [null, { ...empty, has_cache: 'false' },
    { ...empty, age_seconds: 12 }, { ...empty, is_fetching: true },
    { ...empty, age_seconds: -1, last_fetched: null, releases_count: null },
    { ...empty, age_seconds: null, last_fetched: null, releases_count: 4294967296 }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.get_github_cache_status('llama-cpp'), { name: 'DesktopContractError' });
  }
  for (const response of [empty, { ...empty, age_seconds: null, last_fetched: null, releases_count: null, refresh_error: null },
    { ...empty, age_seconds: null, last_fetched: null, releases_count: null, refresh_error: 'GitHub stopped sending the list' }]) {
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.get_github_cache_status('llama-cpp')), response);
  }
});

test('available versions decode rate limits without invented rows and reject malformed releases', async () => {
  const harness = loadCompiledPreload();
  for (const retry_after_secs of [null, 120]) {
    const response = { success: false, rate_limited: true, error: 'Rate limited', retry_after_secs };
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.get_available_versions(false, 'llama-cpp')), response);
  }
  for (const response of [null, { success: true }, { success: true, versions: [{}] },
    { success: true, versions: [], rate_limited: true },
    { success: false, rate_limited: true, error: 'Rate limited' },
    { success: false, rate_limited: true, error: 'Rate limited', retry_after_secs: -1 }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.get_available_versions(false, 'llama-cpp'), { name: 'DesktopContractError' });
  }
});

test('mutation responses reject malformed and mismatched confirmations without retry', async () => {
  const harness = loadCompiledPreload();
  for (const method of ['update_model_notes', 'update_inference_settings']) {
    const argument = method === 'update_model_notes' ? 'text' : [];
    for (const response of [null, {}, { success: 'true', model_id: 'model' },
      { success: true, model_id: 'other' }, { success: true, model_id: 'model', error: 'contradiction' },
      { success: true, model_id: 'model', extra: true }]) {
      harness.respondWith(response);
      const before = harness.invocations.length;
      await assert.rejects(harness.api[method]('model', argument), { name: 'DesktopContractError' });
      assert.equal(harness.invocations.length, before + 1);
    }
  }
  for (const response of [{ success: true, model_id: 'model', notes: null },
    { success: true, model_id: 'model', notes: 42 },
    { success: false, model_id: 'model' },
    { success: false, model_id: 'model', error: 'missing', notes: 'text' }]) {
    harness.respondWith(response);
    await assert.rejects(harness.api.update_model_notes('model', 'text'), { name: 'DesktopContractError' });
  }
  for (const response of [{ success: true, model_id: 'model', notes: ' Exact λ ' },
    { success: true, model_id: 'model' },
    { success: false, model_id: 'model', error: 'Model not found: model' }]) {
    harness.respondWith(response);
    assert.deepEqual(toPlainValue(await harness.api.update_model_notes('model', 'text')), response);
  }
});

const PRELOAD_SOURCE = readFileSync(new URL('../src/preload.ts', import.meta.url), 'utf8');
const MAIN_SOURCE = readFileSync(new URL('../src/main.ts', import.meta.url), 'utf8');
const COMPILED_PRELOAD_SOURCE = readFileSync(
  new URL('../dist/preload.js', import.meta.url),
  'utf8'
);
const COMPILED_PRELOAD_PATH = fileURLToPath(
  new URL('../dist/preload.js', import.meta.url)
);
const COMPILED_WINDOW_PRESENTATION_PATH = fileURLToPath(
  new URL('../dist/window-presentation.js', import.meta.url)
);
const CLOSED_STARTUP_STATES = [
  { status: 'initializing' },
  { status: 'ready', selectionAction: 'select-library', libraryScopeId: null },
  { status: 'ready', selectionAction: 'correct-launch-input', libraryScopeId: null },
  { status: 'ready', selectionAction: 'select-library', libraryScopeId: `display-v1:${'c'.repeat(64)}` },
  ...['invalid', 'unavailable', 'migration-required', 'backend-unavailable'].flatMap((reason) =>
    ['persisted', 'environment', 'argument', 'default'].map((authoritySource) => ({
      status: 'recovery-required',
      reason,
      authoritySource,
      action: authoritySource === 'persisted' || authoritySource === 'default'
        ? 'select-library'
        : 'correct-launch-input',
    }))
  ),
  {
    status: 'recovery-required',
    reason: 'backend-unavailable',
    authoritySource: 'persisted',
    action: 'select-library',
    detail: 'unknown field `hf_model_partition_version`',
  },
];
const CLOSED_SELECTION_RESULTS = [
  { status: 'cancelled' },
  { status: 'restarting' },
  { status: 'not-selectable', action: 'correct-launch-input' },
  {
    status: 'recovery-required',
    reason: 'invalid-selection',
    authorityState: 'unchanged',
  },
  {
    status: 'recovery-required',
    reason: 'chooser-unavailable',
    authorityState: 'unchanged',
  },
  ...[
    'unchanged',
    'replacement-visibility-unknown',
    'published-durability-unavailable',
  ].map((authorityState) => ({
    status: 'recovery-required',
    reason: 'persistence-unavailable',
    authorityState,
  })),
  {
    status: 'recovery-required',
    reason: 'restart-unavailable',
    authorityState: 'published',
  },
];
const MALFORMED_STARTUP_STATES = [
  { status: 'ready' },
  { status: 'ready', launcherRoot: '/sensitive/library' },
  { status: 'ready', selectionAction: 'select-library', libraryScopeId: '/sensitive/library' },
  {
    status: 'recovery-required',
    reason: 'invalid',
    authoritySource: 'environment',
    action: 'select-library',
  },
  ...['', 7, 'x'.repeat(1025)].map((detail) => ({
    status: 'recovery-required',
    reason: 'backend-unavailable',
    authoritySource: 'persisted',
    action: 'select-library',
    detail,
  })),
  {
    status: 'recovery-required',
    reason: 'backend-unavailable',
    authoritySource: 'persisted',
    action: 'select-library',
    launcherRoot: '/sensitive/library',
  },
];
const MALFORMED_SELECTION_RESULTS = [
  { success: false, cancelled: true },
  { status: 'not-selectable', action: 'select-library' },
  { status: 'restarting', launcherRoot: '/sensitive/library' },
  {
    status: 'recovery-required',
    reason: 'invalid-selection',
    authorityState: 'replacement-visibility-unknown',
  },
  {
    status: 'recovery-required',
    reason: 'chooser-unavailable',
    authorityState: 'published',
  },
  {
    status: 'recovery-required',
    reason: 'restart-unavailable',
    authorityState: 'unchanged',
  },
];

function loadCompiledPreload() {
  let exposedApi;
  let invocationResult;
  const invocations = [];
  const requiredModules = [];
  const listeners = new Map();
  const module = { exports: {} };
  const electron = {
    contextBridge: {
      exposeInMainWorld: (name, api) => {
        assert.equal(name, 'electronAPI');
        exposedApi = api;
      },
    },
    ipcRenderer: {
      sendSync: (...args) => {
        invocations.push(args);
        return invocationResult;
      },
      invoke: async (...args) => {
        invocations.push(args);
        return typeof invocationResult === 'function'
          ? invocationResult(...args)
          : invocationResult;
      },
      on: (channel, listener) => {
        const channelListeners = listeners.get(channel) ?? new Set();
        channelListeners.add(listener);
        listeners.set(channel, channelListeners);
      },
      removeListener: (channel, listener) => {
        listeners.get(channel)?.delete(listener);
      },
    },
    webUtils: {
      getPathForFile: () => '',
    },
  };

  runInNewContext(COMPILED_PRELOAD_SOURCE, {
    exports: module.exports,
    module,
    crypto: globalThis.crypto,
    require: (specifier) => {
      requiredModules.push(specifier);
      assert.equal(specifier, 'electron');
      return electron;
    },
  }, { filename: 'dist/preload.js' });
  assert.ok(exposedApi);

  return {
    api: exposedApi,
    emit: (channel, payload) => {
      for (const listener of listeners.get(channel) ?? []) {
        listener({}, payload);
      }
    },
    invocations,
    requiredModules,
    respondWith: (value) => {
      invocationResult = value;
    },
  };
}

function toPlainValue(value) {
  return JSON.parse(JSON.stringify(value));
}

test('a backend refusal reaches the renderer as its own reason, without the IPC wrapper', async () => {
  const harness = loadCompiledPreload();
  const reason = 'Could not resume FLUX.3: a library scan is still using the model library. Try again when it finishes.';
  // What Electron's ipcRenderer.invoke rejects with when main's handler throws.
  const wrapped = new Error(`Error invoking remote method 'api:call': Error: ${reason}`);
  harness.respondWith(() => { throw wrapped; });
  await assert.rejects(harness.api.resume_model_download('download-1'),
    (error) => error.message === reason && error.cause === wrapped);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'resume_model_download', { download_id: 'download-1' }]);

  // Other channels and error classes unwrap the same way.
  harness.respondWith(() => { throw new Error("Error invoking remote method 'theme:get': TypeError: The theme store is unreadable."); });
  await assert.rejects(harness.api.getTheme(), (error) => error.message === 'The theme store is unreadable.');

  harness.respondWith(() => { throw new Error("Error invoking remote method 'api:call': HTTP2Error: The stream was reset."); });
  await assert.rejects(harness.api.resume_model_download('download-1'), (error) => error.message === 'The stream was reset.');

  // A reason that itself starts with an error name keeps it: only one class is removed.
  harness.respondWith(() => { throw new Error("Error invoking remote method 'api:call': Error: ValueError: bad input"); });
  await assert.rejects(harness.api.resume_model_download('download-1'), (error) => error.message === 'ValueError: bad input');

  // A rejection that is not an error object is passed on unchanged.
  harness.respondWith(() => { throw 'refused'; });
  await assert.rejects(harness.api.resume_model_download('download-1'), (error) => error === 'refused');

  // A rejection Electron did not wrap is passed on unchanged.
  const unwrapped = new Error('Python bridge not initialized');
  harness.respondWith(() => { throw unwrapped; });
  await assert.rejects(harness.api.resume_model_download('download-1'), (error) => error === unwrapped);

  // A wrapper with no reason keeps the original error rather than an empty one.
  harness.respondWith(() => { throw new Error("Error invoking remote method 'api:call': Error: "); });
  await assert.rejects(harness.api.resume_model_download('download-1'),
    (error) => error.message === "Error invoking remote method 'api:call': Error: ");

  // A reply that fails its contract is still a contract error, not a backend reason.
  harness.respondWith({ success: false });
  await assert.rejects(harness.api.resume_model_download('download-1'), { name: 'DesktopContractError' });
});

test('notes updates reject malformed values before IPC and preserve supported clears', async () => {
  const harness = loadCompiledPreload();
  for (const notes of [false, 0, 42, [], ['text'], {}, { text: 'notes' }]) {
    await assert.rejects(harness.api.update_model_notes('llm/Exact Model', notes), { name: 'DesktopContractError' });
  }
  await assert.rejects(harness.api.update_model_notes(null, 'text'), { name: 'DesktopContractError' });
  assert.equal(harness.invocations.length, 0);
  harness.respondWith({ success: true, model_id: 'llm/Exact Model' });
  for (const notes of [undefined, null, '', ' \n\t', '  # Exact λ\n\n**notes**  ']) {
    await harness.api.update_model_notes('llm/Exact Model', notes);
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'update_model_notes', {
      model_id: 'llm/Exact Model', ...(notes === undefined ? {} : { notes }),
    }]);
  }
});

test('settings updates reject malformed replacements before IPC and preserve explicit clearing', async () => {
  const harness = loadCompiledPreload();
  const setting = { key: ' Exact key ', label: 'Label λ', param_type: 'Integer', default: null };
  for (const settings of [
    undefined, null, {}, 'clear', [null], [42], [{}], [['key', 'Label', 'Integer', null]],
    [{ ...setting, param_type: 'Float' }], [{ ...setting, key: 42 }],
    [{ key: 'missing-default', label: 'Label', param_type: 'String' }],
    [{ ...setting, extra: true }], [{ ...setting, constraints: { min: '0' } }],
    [{ ...setting, constraints: { extra: true } }], [{ ...setting, constraints: [] }],
    [{ ...setting, default: { nested: [9007199254740992] } }],
  ]) {
    await assert.rejects(harness.api.update_inference_settings('llm/Exact Model', settings), { name: 'DesktopContractError' });
  }
  await assert.rejects(harness.api.update_inference_settings(null, []), { name: 'DesktopContractError' });
  assert.equal(harness.invocations.length, 0);
  harness.respondWith({ success: true, model_id: 'llm/Exact Model' });
  for (const settings of [[], [setting, setting], [{ ...setting, description: null, constraints: {} }],
    [{ ...setting, default: { nested: [null, true, 'λ'] }, constraints: { allowed_values: [null, { value: 'Exact' }], min: null, max: 1.5 } }]]) {
    await harness.api.update_inference_settings('llm/Exact Model', settings);
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'update_inference_settings', { model_id: 'llm/Exact Model', settings }]);
  }
});

test('library metadata preserves omission and rejects invalid nested payloads in preload', async () => {
  const harness = loadCompiledPreload();
  const empty = { success: true, model_id: 'llm/Exact Model' };
  for (const malformed of [
    { ...empty, success: false }, { ...empty, stored_metadata: null },
    { ...empty, stored_metadata: [] }, { ...empty, effective_metadata: 'text' },
    { ...empty, embedded_metadata: { file_type: 'gguf', metadata: [] } },
    { ...empty, stored_metadata: { nested: [9007199254740992] } },
    { ...empty, primary_file: null }, { ...empty, component_manifest: null },
    { ...empty, component_manifest: [{ name: 'unet', relative_path: 'unet', state: 'unknown', source_library: null, class_name: null }] },
  ]) {
    harness.respondWith(malformed);
    await assert.rejects(harness.api.get_library_model_metadata('llm/Exact Model'), { name: 'DesktopContractError' });
  }
  harness.respondWith(empty);
  assert.deepEqual(toPlainValue(await harness.api.get_library_model_metadata('llm/Exact Model')), empty);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'get_library_model_metadata', { model_id: 'llm/Exact Model' }]);
});

test('inference settings are decoded before the bundled preload exposes them', async () => {
  const harness = loadCompiledPreload();
  const valid = { success: true, model_id: 'model-1', applied_by_pumas: false, inference_settings: [{
    key: 'context', label: 'Context', param_type: 'Integer', default: 4096,
    description: null, constraints: { min: null, max: null, allowed_values: null },
  }] };
  for (const malformed of [
    { ...valid, success: false }, { ...valid, inference_settings: null },
    { ...valid, inference_settings: [{ ...valid.inference_settings[0], param_type: 'Float' }] },
    { ...valid, inference_settings: [{ ...valid.inference_settings[0], description: 42 }] },
    { ...valid, inference_settings: [{ ...valid.inference_settings[0], default: { nested: [9007199254740992] } }] },
  ]) {
    harness.respondWith(malformed);
    await assert.rejects(harness.api.get_inference_settings('model-1'), { name: 'DesktopContractError' });
  }
  harness.respondWith(valid);
  assert.deepEqual(toPlainValue(await harness.api.get_inference_settings('model-1')), valid);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'get_inference_settings', { model_id: 'model-1' }]);
});

test('HF download-details requests reject malformed selections before IPC', async () => {
  const harness = loadCompiledPreload();
  harness.respondWith({ success: false, error: 'Operation failed.' });
  for (const [repo, quants] of [
    [42, []], [null, []], ['acme/Model', 'Q4_K_M'],
    ['acme/Model', [42]], ['acme/Model', ['Q4_K_M', null]],
    ['acme/Model', { quant: 'Q4_K_M' }],
  ]) {
    await assert.rejects(harness.api.get_hf_download_details(repo, quants), error => {
      assert.equal(error.name, 'DesktopContractError');
      assert.equal(error.status, 'invalid');
      return true;
    });
  }
  assert.equal(harness.invocations.length, 0);
  for (const quants of [undefined, null, [], [' Q4_K_M ', 'Q4_K_M', 'Q4_K_M', 'é']]) {
    await harness.api.get_hf_download_details('Owner/Exact.Repo', quants);
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)), [
      'api:call', 'get_hf_download_details', {
        repo_id: 'Owner/Exact.Repo', ...(quants === undefined ? {} : { quants }),
      },
    ]);
  }
});

test('HF download details are decoded before the bundled preload exposes them', async () => {
  const harness = loadCompiledPreload();
  const details = {
    repoId: 'acme/Model',
    downloadOptions: [
      { quant: 'Q4_K_M', sizeBytes: 4096 },
      { quant: 'original', sizeBytes: null, fileGroup: {
        filenames: ['weights/part-02.safetensors', 'weights/part-01.safetensors'],
        shardCount: 2, label: 'weights',
      } },
    ],
    totalSizeBytes: null,
  };
  const response = { success: true, details };
  harness.respondWith(response);
  assert.deepEqual(toPlainValue(await harness.api.get_hf_download_details(details.repoId, ['Q4_K_M'])), response);
  assert.deepEqual(toPlainValue(harness.invocations), [
    ['api:call', 'get_hf_download_details', { repo_id: 'acme/Model', quants: ['Q4_K_M'] }],
  ]);
  for (const invalid of [
    { success: true },
    { ...response, details: { ...details, totalSizeBytes: 9007199254740992 } },
    { ...response, details: { ...details, downloadOptions: [{ quant: 'Q4_K_M', sizeBytes: -1 }] } },
    { ...response, details: { ...details, downloadOptions: [{ quant: 'original', sizeBytes: null, fileGroup: {
      filenames: [123], shardCount: 1, label: 'weights',
    } }] } },
    { success: false, details },
  ]) {
    harness.respondWith(invalid);
    await assert.rejects(harness.api.get_hf_download_details(details.repoId), error => {
      assert.equal(error.name, 'DesktopContractError');
      assert.equal(error.status, 'invalid');
      return true;
    });
  }
});

test('backend setup preload preserves selection and retry tokens without automatic retry', async () => {
  const harness = loadCompiledPreload();
  const token = '2e038924-e0e3-4266-95ef-f7a02997b7b6';
  const setup = {operationId:token, status:'completed', error:null};
  harness.respondWith({success:true, setup});
  for (const backend of ['python_conversion', 'llama_cpp', 'nvfp4', 'sherry']) {
    for (const previous of [undefined, null, token]) {
      const before = harness.invocations.length;
      assert.deepEqual(toPlainValue(await harness.api.start_backend_setup(backend, previous)), {success:true, setup});
      assert.equal(harness.invocations.length, before + 1);
      assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'start_backend_setup', {backend, expected_previous_operation_id:previous ?? null}]);
    }
    assert.deepEqual(toPlainValue(await harness.api.get_backend_setup(backend)), {success:true, setup});
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'get_backend_setup', {backend}]);
  }
  harness.respondWith({success:true, setup:null});
  assert.deepEqual(toPlainValue(await harness.api.get_backend_setup('nvfp4')), {success:true, setup:null});
  await assert.rejects(harness.api.start_backend_setup('nvfp4'), {status:'invalid'});
  // A failed setup carries its public reason to the renderer.
  const failed = {...setup, status:'failed', error:'llama.cpp build failed: cmake exited with status 1'};
  harness.respondWith({success:true, setup:failed});
  assert.deepEqual(toPlainValue(await harness.api.get_backend_setup('sherry')), {success:true, setup:failed});
  for (const response of [
    {success:false, setup},
    {success:true, setup:{...setup, error:'completed setups have no failure reason'}},
    {success:true, setup:{...setup, status:'failed', error:null}},
    {success:true, setup:{...setup, status:'failed', error:'x'.repeat(1025)}},
  ]) {
    harness.respondWith(response);
    const before = harness.invocations.length;
    await assert.rejects(harness.api.get_backend_setup('sherry'), {status:'invalid'});
    await assert.rejects(harness.api.start_backend_setup('sherry', token), {status:'invalid'});
    assert.equal(harness.invocations.length, before + 2, 'invalid responses never trigger fallback or retry');
  }
  const beforeRejection = harness.invocations.length;
  harness.respondWith(Promise.reject(new Error('RPC method unavailable')));
  await assert.rejects(harness.api.start_backend_setup('nvfp4'), /RPC method unavailable/);
  assert.equal(harness.invocations.length, beforeRejection + 1, 'unsupported RPC never falls back to blocking setup');
  const before = harness.invocations.length;
  for (const backend of [undefined, null, false, 'LlamaCpp', 'unknown']) {
    assert.throws(() => harness.api.get_backend_setup(backend), {status:'invalid'});
    assert.throws(() => harness.api.start_backend_setup(backend), {status:'invalid'});
  }
  for (const previous of ['', token.toUpperCase(), `${token}\n`, 42]) {
    assert.throws(() => harness.api.start_backend_setup('llama_cpp', previous), {status:'invalid'});
  }
  assert.equal(harness.invocations.length, before, 'invalid arguments never reach IPC');
});

test('model import selection crosses the bundled preload as a closed desktop outcome', async () => {
  const { chooseModelImportPaths } = await import('../dist/model-import-picker.js');
  const harness = loadCompiledPreload();
  for (const native of [{canceled:true,filePaths:[]}, {canceled:false,filePaths:['/models/ e\u0301.gguf','/models/ e\u0301.gguf']}]) {
    const produced = await chooseModelImportPaths(async () => native);
    harness.respondWith(produced);
    assert.deepEqual(toPlainValue(await harness.api.open_model_import_dialog()), toPlainValue(produced));
  }
  harness.respondWith({status:'selected',paths:[]});
  assert.deepEqual(toPlainValue(await harness.api.open_model_import_dialog()), {status:'invalid'});
  harness.respondWith(Promise.reject(new Error('/private/native-failure')));
  assert.deepEqual(toPlainValue(await harness.api.open_model_import_dialog()), {status:'unavailable'});
  assert.equal(harness.invocations.every(([channel]) => channel === 'dialog:openFile'), true);
});

test('partial recovery bridge sends only the current model ticket request', async () => {
  const harness = loadCompiledPreload();
  const recoveryToken = `v1:${'a'.repeat(64)}`;
  harness.respondWith({ success: false, action: 'none', download_id: null, status: null, reason_code: 'recover_failed', error: 'The partial download could not be resumed.' });
  await harness.api.resume_partial_download('llm/example', recoveryToken);
  assert.deepEqual(toPlainValue(harness.invocations), [
    ['api:call', 'resume_partial_download', { modelId: 'llm/example', recoveryToken }],
  ]);
  assert.equal('recover_download' in harness.api, false);
  assert.equal('list_interrupted_downloads' in harness.api, false);
});

test('launcher bootstrap synchronously decodes terminal display scope without a filesystem path', () => {
  const harness = loadCompiledPreload();
  const ready = {
    status: 'ready', selectionAction: 'select-library', libraryScopeId: `display-v1:${'b'.repeat(64)}`,
  };
  harness.respondWith(ready);
  assert.deepEqual(toPlainValue(harness.api.get_launcher_root_bootstrap()), ready);
  assert.deepEqual(toPlainValue(harness.invocations), [['launcher:getRootBootstrap']]);
  for (const libraryScopeId of ['/models/library', '', undefined]) {
    harness.respondWith({ ...ready, libraryScopeId });
    assert.throws(() => harness.api.get_launcher_root_bootstrap(), /Invalid launcher-root startup state/);
  }
  harness.respondWith({ ...ready, libraryScopeId: null });
  assert.equal(harness.api.get_launcher_root_bootstrap().libraryScopeId, null);
});

function sandboxedPreloadHarnessSource() {
  const startupValues = [
    ...CLOSED_STARTUP_STATES,
    ...MALFORMED_STARTUP_STATES,
  ];
  const selectionValues = [
    ...CLOSED_SELECTION_RESULTS,
    ...MALFORMED_SELECTION_RESULTS,
  ];
  const rendererProbe = `(async () => {
    const startup = [];
    const bootstrap = [];
    const bootstrapErrors = [];
    for (let index = 0; index < ${CLOSED_STARTUP_STATES.length}; index += 1) {
      bootstrap.push(window.electronAPI.get_launcher_root_bootstrap());
    }
    for (let index = 0; index < ${MALFORMED_STARTUP_STATES.length}; index += 1) {
      try { window.electronAPI.get_launcher_root_bootstrap(); }
      catch (error) { bootstrapErrors.push(error.message); }
    }
    const selection = [];
    for (let index = 0; index < ${CLOSED_STARTUP_STATES.length}; index += 1) {
      startup.push(await window.electronAPI.get_launcher_root_state());
    }
    const startupErrors = [];
    for (let index = 0; index < ${MALFORMED_STARTUP_STATES.length}; index += 1) {
      try { await window.electronAPI.get_launcher_root_state(); }
      catch (error) { startupErrors.push(error.message); }
    }
    for (let index = 0; index < ${CLOSED_SELECTION_RESULTS.length}; index += 1) {
      selection.push(await window.electronAPI.select_launcher_root());
    }
    const selectionErrors = [];
    for (let index = 0; index < ${MALFORMED_SELECTION_RESULTS.length}; index += 1) {
      try { await window.electronAPI.select_launcher_root(); }
      catch (error) { selectionErrors.push(error.message); }
    }
    let timeoutCalls = 0;
    const unsubscribeTimeout = window.electronAPI.onLauncherRootPresentationTimeout(() => {
      timeoutCalls += 1;
    });
    await window.electronAPI.notify_launcher_root_presentation_committed('ready');
    unsubscribeTimeout();
    return {
      hasBridge: typeof window.electronAPI === 'object',
      startup,
      bootstrap,
      bootstrapErrors,
      startupErrors,
      selection,
      selectionErrors,
      timeoutCalls,
    };
  })()`;

  return `
const { app, BrowserWindow, ipcMain } = require('electron');
const preloadPath = process.argv.at(-2);
const windowPresentationPath = process.argv.at(-1);
const {
  createWindowPresentationOwner,
  frameContainsWindowPresentationMarker,
  WINDOW_PRESENTATION_MARKER_CSS,
} = require(windowPresentationPath);
const startupValues = ${JSON.stringify(startupValues)};
const selectionValues = ${JSON.stringify(selectionValues)};
const expectedStartup = ${JSON.stringify(CLOSED_STARTUP_STATES)};
const expectedSelection = ${JSON.stringify(CLOSED_SELECTION_RESULTS)};
let startupIndex = 0;
let bootstrapIndex = 0;
let selectionIndex = 0;
const presentationCommits = [];
let presentationOwner;
let oracleWindow;
ipcMain.handle('launcher:getRootState', () => startupValues[startupIndex++]);
ipcMain.on('launcher:getRootBootstrap', (event) => {
  event.returnValue = event.sender === oracleWindow?.webContents &&
    event.senderFrame === oracleWindow.webContents.mainFrame
    ? startupValues[bootstrapIndex++] : null;
});
ipcMain.handle('launcher:chooseLibraryRoot', () => selectionValues[selectionIndex++]);
ipcMain.handle('launcher-root:presentation-committed', (event, presentation) => {
  presentationCommits.push(presentation);
  if (
    presentationOwner &&
    oracleWindow &&
    event.sender === oracleWindow.webContents &&
    event.senderFrame === oracleWindow.webContents.mainFrame
  ) {
    presentationOwner.rendererCommitted({
      currentTopDocument: true,
      presentation,
    });
  }
});
const deadline = setTimeout(() => {
  process.stderr.write('PUMAS_PRELOAD_ORACLE_TIMEOUT\\n');
  app.exit(2);
}, 10000);

app.whenReady().then(async () => {
  const failures = [];
  const window = new BrowserWindow({
    show: false,
    webPreferences: {
      preload: preloadPath,
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      webSecurity: true,
    },
  });
  oracleWindow = window;
  let frameSubscription;
  let markerFrames = 0;
  let markerFreeFramesAfterMarker = 0;
  let showCalls = 0;
  let settleShown;
  const shown = new Promise((resolve) => {
    settleShown = resolve;
  });
  presentationOwner = createWindowPresentationOwner({
    getAuthoritativeStatus: () => 'ready',
    schedule: (callback, delayMs) => setTimeout(callback, delayMs),
    clearScheduled: (handle) => clearTimeout(handle),
    subscribeToPresentationFrames: (callback) => {
      frameSubscription = callback;
      window.webContents.beginFrameSubscription(false, callback);
    },
    unsubscribeFromPresentationFrames: () => {
      window.webContents.endFrameSubscription();
      frameSubscription = undefined;
    },
    insertPresentationMarker: (onInserted, onUnavailable) => {
      void window.webContents.insertCSS(WINDOW_PRESENTATION_MARKER_CSS).then(
        onInserted,
        onUnavailable
      );
    },
    removePresentationMarker: (markerHandle, onRemoved, onUnavailable) => {
      if (typeof markerHandle !== 'string') {
        onUnavailable();
        return;
      }
      void window.webContents.removeInsertedCSS(markerHandle).then(
        onRemoved,
        onUnavailable
      );
    },
    invalidatePresentationFrame: () => window.webContents.invalidate(),
    frameContainsPresentationMarker: (frame) => {
      const containsMarker = frameContainsWindowPresentationMarker(frame);
      if (containsMarker) {
        markerFrames += 1;
      } else if (markerFrames > 0) {
        markerFreeFramesAfterMarker += 1;
      }
      return containsMarker;
    },
    showWindow: () => {
      showCalls += 1;
      if (markerFrames < 1 || markerFreeFramesAfterMarker < 1 || frameSubscription) {
        failures.push('show-before-marker-barrier');
      }
      window.show();
      settleShown();
    },
    focusWindow: () => window.focus(),
    reportFocusUnavailable: () => failures.push('focus-unavailable'),
    sendVisibilityTimeout: () => failures.push('unexpected-timeout'),
    showNativeFatal: () => failures.push('native-fatal'),
    destroyWindow: () => window.destroy(),
    quitApplication: () => failures.push('fatal-quit'),
  }, {
    presentationDeadlineMs: 30_000,
    fallbackGraceMs: 2_000,
  });
  window.on('ready-to-show', () => presentationOwner.browserReady());
  window.webContents.on('did-frame-finish-load', (_event, isMainFrame) => {
    if (isMainFrame) {
      presentationOwner.documentReady();
    }
  });
  window.webContents.on('preload-error', () => failures.push('preload-error'));
  window.webContents.on('did-fail-load', () => failures.push('did-fail-load'));
  window.webContents.on('render-process-gone', () => failures.push('render-process-gone'));
  window.webContents.on('unresponsive', () => failures.push('unresponsive'));
  await window.loadURL('data:text/html,<html><body>preload oracle</body></html>');
  window.webContents.send('launcher-root:presentation-timeout');
  const result = await window.webContents.executeJavaScript(${JSON.stringify(rendererProbe)});
  await shown;
  const correctStartupErrors = result.startupErrors.length === ${MALFORMED_STARTUP_STATES.length} &&
    result.startupErrors.every((message) => message === 'Invalid launcher-root startup state.');
  const correctSelectionErrors = result.selectionErrors.length === ${MALFORMED_SELECTION_RESULTS.length} &&
    result.selectionErrors.every((message) => message === 'Invalid launcher-root selection result.');
  const correct = failures.length === 0 &&
    result.hasBridge &&
    JSON.stringify(result.bootstrap) === JSON.stringify(expectedStartup) &&
    result.bootstrapErrors.length === ${MALFORMED_STARTUP_STATES.length} &&
    result.bootstrapErrors.every((message) => message === 'Invalid launcher-root startup state.') &&
    JSON.stringify(result.startup) === JSON.stringify(expectedStartup) &&
    JSON.stringify(result.selection) === JSON.stringify(expectedSelection) &&
    correctStartupErrors &&
    correctSelectionErrors &&
    result.timeoutCalls === 1 &&
    JSON.stringify(presentationCommits) === JSON.stringify(['ready']) &&
    showCalls === 1 &&
    markerFrames >= 1 &&
    markerFreeFramesAfterMarker >= 1;
  clearTimeout(deadline);
  window.destroy();
  process.stdout.write(correct ? 'PUMAS_PRELOAD_ORACLE_OK\\n' : 'PUMAS_PRELOAD_ORACLE_MISMATCH\\n');
  app.exit(correct ? 0 : 1);
}).catch(() => {
  clearTimeout(deadline);
  process.stderr.write('PUMAS_PRELOAD_ORACLE_FAILURE\\n');
  app.exit(1);
});
`;
}

async function runSandboxedPreloadOracle() {
  // Electron 43 can download on require. Resolve it only for the opted-in
  // native oracle, never while loading otherwise offline contract tests.
  const electronBinaryPath = createRequire(import.meta.url)('electron');
  const temporaryDirectory = mkdtempSync(join(tmpdir(), 'pumas-preload-oracle-'));
  const harnessPath = join(temporaryDirectory, 'main.cjs');
  writeFileSync(harnessPath, sandboxedPreloadHarnessSource(), 'utf8');
  const environment = { ...process.env };
  delete environment.ELECTRON_RUN_AS_NODE;

  try {
    const child = spawn(electronBinaryPath, [
      '--disable-gpu',
      '--disable-dev-shm-usage',
      harnessPath,
      COMPILED_PRELOAD_PATH,
      COMPILED_WINDOW_PRESENTATION_PATH,
    ], {
      detached: true,
      env: environment,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', (chunk) => {
      stdout += chunk;
    });
    child.stderr.on('data', (chunk) => {
      stderr += chunk;
    });

    let forcedTermination = false;
    const outcome = await new Promise((resolve, reject) => {
      const deadline = setTimeout(() => {
        forcedTermination = true;
        try {
          process.kill(-child.pid, 'SIGKILL');
        } catch (error) {
          if (error.code !== 'ESRCH') {
            reject(error);
          }
        }
      }, 12_000);
      child.once('error', (error) => {
        clearTimeout(deadline);
        reject(error);
      });
      child.once('close', (code, signal) => {
        clearTimeout(deadline);
        resolve({ code, signal, forcedTermination });
      });
    });

    await waitForProcessGroupExit(child.pid, 2_000);
    assert.deepEqual(
      outcome,
      { code: 0, signal: null, forcedTermination: false },
      `${stdout}\n${stderr}`
    );
    assert.match(stdout, /PUMAS_PRELOAD_ORACLE_OK/);
    assert.doesNotMatch(
      `${stdout}\n${stderr}`,
      /Unable to load preload|module not found|preload-error/i
    );
  } finally {
    rmSync(temporaryDirectory, { recursive: true, force: true });
  }
}

async function waitForProcessGroupExit(processGroupId, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (processGroupExists(processGroupId) && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  assert.equal(processGroupExists(processGroupId), false);
}

function processGroupExists(processGroupId) {
  try {
    process.kill(-processGroupId, 0);
    return true;
  } catch (error) {
    if (error.code === 'ESRCH') {
      return false;
    }
    throw error;
  }
}

function preloadRpcMethodNames() {
  return [
    ...new Set(
      [...PRELOAD_SOURCE.matchAll(/(?:apiCall|validatedApiCall)\('([^']+)'/g)]
        .map((match) => match[1])
        .filter((methodName) => methodName !== undefined)
    ),
  ].sort();
}

test('preload apiCall methods are registered or tracked deferred drift', () => {
  const registeredMethods = new Set(RPC_METHOD_REGISTRY.methods);
  const unregisteredMethods = preloadRpcMethodNames()
    .filter((methodName) => !registeredMethods.has(methodName))
    .sort();

  assert.deepEqual(unregisteredMethods, DEFERRED_UNREGISTERED_PRELOAD_METHODS);
});

test('preload decodes pull snapshots with the declarations their push streams use', async () => {
  const harness = loadCompiledPreload();
  const network = {
    success: true, total_requests: 3, successful_requests: 2, failed_requests: 1,
    circuit_breaker_rejections: 0, retries: 1, success_rate: 0.66, circuit_states: { 'huggingface.co': 'closed' },
    is_offline: false,
  };
  for (const invalid of [null, {}, { ...network }]) {
    harness.respondWith(invalid);
    await assert.rejects(harness.api.get_status_telemetry_snapshot(), { name: 'DesktopContractError' });
  }
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'get_status_telemetry_snapshot', {}]);
});

test('preload decodes credential, import and delete requests before IPC', async () => {
  const harness = loadCompiledPreload();
  harness.respondWith({ success: true });
  await harness.api.set_hf_token('hf_synthetic');
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'set_hf_token', { token: 'hf_synthetic' }]);
  await harness.api.set_github_token('ghp_synthetic');
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'set_github_token', { token: 'ghp_synthetic' }]);
  harness.respondWith({ success: true, imported: 0, failed: 0, results: [] });
  await harness.api.import_batch([{ path: '/m/a.gguf', family: 'llama', official_name: 'A', repo_id: undefined }]);
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)),
    ['api:call', 'import_batch', { imports: [{ path: '/m/a.gguf', family: 'llama', official_name: 'A' }] }]);
  harness.respondWith({ success: true });
  await harness.api.delete_model_with_cascade('llm/a');
  assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['api:call', 'delete_model_with_cascade', { model_id: 'llm/a' }]);

  const before = harness.invocations.length;
  assert.throws(() => harness.api.set_hf_token(42), { name: 'DesktopContractError' });
  assert.throws(() => harness.api.set_github_token(42), { name: 'DesktopContractError' });
  assert.throws(() => harness.api.import_batch([{ path: '/m/a.gguf' }]), { name: 'DesktopContractError' });
  assert.throws(() => harness.api.delete_model_with_cascade(['llm/a']), { name: 'DesktopContractError' });
  assert.equal(harness.invocations.length, before, 'invalid requests never reach IPC');
});

test('preload runtime-decodes launcher-root startup and selection IPC values', () => {
  assert.match(
    PRELOAD_SOURCE,
    /get_launcher_root_state:\s*async\s*\(\)\s*=>\s*\{[\s\S]*?decodeLauncherRootStartupState\([\s\S]*?launcher:getRootState/
  );
  assert.match(
    PRELOAD_SOURCE,
    /select_launcher_root:\s*async\s*\(\)\s*=>\s*\{[\s\S]*?decodeLauncherRootSelectionResult\([\s\S]*?launcher:chooseLibraryRoot/
  );
});

test('compiled sandboxed preload loads only the accepted Electron runtime module', () => {
  assert.deepEqual(loadCompiledPreload().requiredModules, ['electron']);
});

test('compiled preload accepts every closed launcher-root state', async () => {
  const runtime = loadCompiledPreload();

  for (const state of CLOSED_STARTUP_STATES) {
    runtime.respondWith(state);
    assert.deepEqual(toPlainValue(await runtime.api.get_launcher_root_state()), state);
  }
  for (const result of CLOSED_SELECTION_RESULTS) {
    runtime.respondWith(result);
    assert.deepEqual(toPlainValue(await runtime.api.select_launcher_root()), result);
  }
});

test('compiled preload rejects malformed launcher-root values without private detail', async () => {
  const runtime = loadCompiledPreload();

  for (const state of MALFORMED_STARTUP_STATES) {
    runtime.respondWith(state);
    await assert.rejects(
      runtime.api.get_launcher_root_state(),
      (error) => {
        assert.equal(error.name, 'LauncherRootRecoveryContractError');
        assert.equal(error.code, 'launcher_root_contract_invalid');
        assert.equal(error.message, 'Invalid launcher-root startup state.');
        return true;
      }
    );
  }
  for (const result of MALFORMED_SELECTION_RESULTS) {
    runtime.respondWith(result);
    await assert.rejects(
      runtime.api.select_launcher_root(),
      (error) => {
        assert.equal(error.name, 'LauncherRootRecoveryContractError');
        assert.equal(error.code, 'launcher_root_contract_invalid');
        assert.equal(error.message, 'Invalid launcher-root selection result.');
        return true;
      }
    );
  }
});

test('compiled preload exposes a one-shot presentation acknowledgement and latched timeout', async () => {
  const runtime = loadCompiledPreload();
  runtime.emit('launcher-root:presentation-timeout');
  let timeoutCalls = 0;
  const unsubscribe = runtime.api.onLauncherRootPresentationTimeout(() => {
    timeoutCalls += 1;
  });

  assert.equal(timeoutCalls, 1);
  await runtime.api.notify_launcher_root_presentation_committed('ready');
  assert.deepEqual(toPlainValue(runtime.invocations.at(-1)), [
    'launcher-root:presentation-committed',
    'ready',
  ]);
  unsubscribe();
  runtime.emit('launcher-root:presentation-timeout');
  assert.equal(timeoutCalls, 1);
});

test('pinned Electron loads the compiled preload in the production sandbox', {
  skip: process.platform !== 'linux' ||
    process.env.PUMAS_RUN_REAL_ELECTRON_PRELOAD_ORACLE !== '1',
  timeout: 20_000,
}, async () => {
  await runSandboxedPreloadOracle();
});

test('main composes one selection owner and requests relaunch before delayed quit', () => {
  const ownerStart = MAIN_SOURCE.indexOf(
    'const selectLauncherRoot = createLauncherRootSelectionHandler({'
  );
  const handlerStart = MAIN_SOURCE.indexOf(
    "ipcMain.handle('launcher:getRootState'"
  );
  assert.ok(ownerStart >= 0);
  assert.ok(handlerStart > ownerStart);

  const ownerSource = MAIN_SOURCE.slice(ownerStart, handlerStart);
  const relaunchCall = ownerSource.indexOf('app.relaunch(');
  const delayedQuit = ownerSource.indexOf('setTimeout(');
  assert.ok(relaunchCall >= 0);
  assert.match(ownerSource, /requestRestart: \(\) => restartWithLibraryVolume\(null\)/);
  assert.ok(delayedQuit > relaunchCall);
  assert.match(
    MAIN_SOURCE.slice(handlerStart),
    /launcher:chooseLibraryRoot[\s\S]*?await selectLauncherRoot\(launcherRootStartupState\)/
  );
});

test('main delegates first visibility to one current-document presentation owner', () => {
  assert.match(
    MAIN_SOURCE,
    /const WINDOW_PRESENTATION_DEADLINE_MS =\s*startupLimitMs\(requestedLibraryVolume\(process\.argv\)\) \+ PRESENTATION_COMMIT_GRACE_MS;[\s\S]*?const WINDOW_PRESENTATION_FALLBACK_GRACE_MS = 2_000;/
  );
  assert.match(
    MAIN_SOURCE,
    /createWindowPresentationOwner\([\s\S]*?presentationDeadlineMs:\s*WINDOW_PRESENTATION_DEADLINE_MS[\s\S]*?fallbackGraceMs:\s*WINDOW_PRESENTATION_FALLBACK_GRACE_MS/
  );
  assert.match(
    MAIN_SOURCE,
    /ipcMain\.handle\([\s\S]*?LAUNCHER_ROOT_PRESENTATION_COMMITTED_CHANNEL[\s\S]*?currentTopDocument:\s*isApplicationSender\(event\)/
  );
  assert.match(MAIN_SOURCE, /handleBrowserReady[\s\S]*?\.browserReady\(\)/);
  assert.match(MAIN_SOURCE, /\.on\('ready-to-show',\s*handleBrowserReady\)/);
  assert.doesNotMatch(MAIN_SOURCE, /\.on\('ready-to-show',[\s\S]{0,180}?\.show\(\)/);
  assert.match(
    MAIN_SOURCE,
    /handleDocumentChanged[\s\S]*?isMainFrame\s*&&\s*!isInPlace[\s\S]*?\.documentChanged\(\)/
  );
  assert.match(MAIN_SOURCE, /\.on\('did-start-navigation',\s*handleDocumentChanged\)/);
  assert.match(
    MAIN_SOURCE,
    /handleDocumentReady[\s\S]*?isMainFrame[\s\S]*?\.documentReady\(\)/
  );
  assert.match(MAIN_SOURCE, /\.on\('did-frame-finish-load',\s*handleDocumentReady\)/);
  assert.match(MAIN_SOURCE, /handlePreloadFailure[\s\S]*?\.preloadFailed\(\)/);
  assert.match(MAIN_SOURCE, /\.on\('preload-error',\s*handlePreloadFailure\)/);
  assert.match(MAIN_SOURCE, /focusExistingWindow\([\s\S]*?\.focusRequested\(\)/);
});

test('main preserves a closed nonzero presentation-fatal exit through cleanup', () => {
  assert.match(
    MAIN_SOURCE,
    /let applicationExitCode = 0;[\s\S]*?function requestApplicationExit\(exitCode:[\s\S]*?Math\.max\(applicationExitCode, exitCode\)[\s\S]*?app\.quit\(\)/
  );
  assert.match(
    MAIN_SOURCE,
    /async function createWindow\(\): Promise<'shown' \| 'fatal' \| 'closed'>[\s\S]*?return await presentationTerminal;/
  );
  assert.match(
    MAIN_SOURCE,
    /createdWindow\.on\('closed',[\s\S]*?settlePresentationTerminal\('closed'\)/
  );
  assert.match(
    MAIN_SOURCE,
    /const presentationStatus = await createWindow\(\);[\s\S]*?presentationStatus !== 'shown'[\s\S]*?return;/
  );
  assert.doesNotMatch(
    MAIN_SOURCE,
    /presentationOwner\.loadFailed\(\);\s*throw new Error/
  );
  assert.match(
    MAIN_SOURCE,
    /quitApplication:\s*\(\)\s*=>\s*\{[\s\S]*?requestApplicationExit\(1\)/
  );
  assert.match(
    MAIN_SOURCE,
    /app\.on\('before-quit',[\s\S]*?void cleanup\(\)\.then\([\s\S]*?app\.exit\(applicationExitCode\)[\s\S]*?Cleanup failed\.[\s\S]*?Math\.max\(applicationExitCode, 1\)[\s\S]*?app\.exit\(applicationExitCode\)/
  );
  assert.doesNotMatch(MAIN_SOURCE, /app\.exit\(0\)/);
});

test('deferred preload drift exceptions still describe live drift', () => {
  const registeredMethods = new Set(RPC_METHOD_REGISTRY.methods);
  const preloadMethods = new Set(preloadRpcMethodNames());

  for (const methodName of DEFERRED_UNREGISTERED_PRELOAD_METHODS) {
    assert.ok(preloadMethods.has(methodName), `${methodName} is no longer forwarded by preload`);
    assert.ok(!registeredMethods.has(methodName), `${methodName} is now registered`);
  }
});

test('cached-liveness routes remain unexposed by the actual preload API', () => {
  const harness = loadCompiledPreload();
  assert.equal(Object.hasOwn(harness.api, 'is_ollama_running'), false);
  assert.equal(Object.hasOwn(harness.api, 'is_torch_running'), false);
  assert.equal(harness.invocations.length, 0);
});

test('compiled bundle preload forwards complete anonymous/authenticated pins and decodes aggregate observations', async () => {
  const harness=loadCompiledPreload();const id='c3f7d104-1234-4321-abcd-aaaaaaaaaaaa';
  const source={operation_id:id,endpoint:'https://source.invalid',region:'fixture-region',bucket:'fixture-bucket',addressing:'path',family:'fixture',official_name:'Bundle',primary_logical_path:'weights.gguf',
    files:[{key:'models/shared',version_id:'v1',logical_path:'weights.gguf',sha256:'a'.repeat(64)},{key:'models/shared',version_id:'v2',logical_path:'config/data.json',sha256:'b'.repeat(64)}]};
  const running={status:'running',operation_id:id,progress:{phase:'acquiring',downloaded_for_current_file:'1'}};
  harness.respondWith(running);await harness.api.start_s3_model_bundle_import(source);
  assert.equal(harness.invocations.at(-1)?.[1],'start_s3_model_bundle_import');assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]),source);
  const request={source,credentials:{access_key_id:'synthetic-bundle-preload-key',secret_access_key:'synthetic-bundle-preload-secret'}};
  harness.respondWith(running);await harness.api.start_authenticated_s3_model_bundle_import(request);
  assert.equal(harness.invocations.at(-1)?.[1],'start_authenticated_s3_model_bundle_import');assert.deepEqual(toPlainValue(harness.invocations.at(-1)?.[2]),request);
  const observation={outcome:running,bundle_progress:{file_index:1,files_total:2,files_acquired:1,bytes_acquired:'9007199254740993',total_expected_bytes:'18446744073709551615',total_bytes_observed:'9007199254740994'}};
  harness.respondWith(observation);assert.deepEqual(toPlainValue(await harness.api.get_s3_model_bundle_import(id)),observation);
  harness.respondWith({...observation,bundle_progress:{...observation.bundle_progress,secret:'synthetic-bundle-preload-secret'}});
  await assert.rejects(()=>harness.api.get_s3_model_bundle_import(id),error=>!String(error).includes('synthetic-bundle-preload-secret'));
});


test('library upgrade requires both confirmations and sends no renderer-supplied root', async () => {
  const harness = loadCompiledPreload();
  const confirmation = { oldWritersStopped: true, noDowngradeAccepted: true };
  for (const value of [null, {}, { ...confirmation, oldWritersStopped: false }, { ...confirmation, root: '/private/root' }]) {
    const before = harness.invocations.length;
    await assert.rejects(harness.api.upgrade_launcher_library(value), /both confirmations/);
    assert.equal(harness.invocations.length, before);
  }
  for (const result of [{ status: 'unavailable' }, { status: 'upgraded' }, { status: 'failed', stage: 'upgrade' },
    { status: 'failed', stage: 'open' }, { status: 'ready', state: { status: 'ready', selectionAction: 'select-library', libraryScopeId: null } }]) {
    harness.respondWith(result);
    assert.deepEqual(toPlainValue(await harness.api.upgrade_launcher_library(confirmation)), result);
    assert.deepEqual(toPlainValue(harness.invocations.at(-1)), ['launcher:upgradeLibrary', confirmation]);
  }
  for (const result of [{ status: 'ready' }, { status: 'ready', state: { status: 'initializing' } },
    { status: 'failed', stage: 'unknown' }, { status: 'upgraded', backup: '/private/root' }]) {
    harness.respondWith(result);
    await assert.rejects(harness.api.upgrade_launcher_library(confirmation), error => error.name === 'LauncherRootRecoveryContractError' && !error.message.includes('/private'));
  }
});

test('compiled preload preserves every retained-download outcome and closes request shapes', async () => {
  const harness = loadCompiledPreload();
  const request = { downloadId: 'legacy-fixture', attemptId: 'c3f7d104-1234-4321-abcd-aaaaaaaaaaaa',
    candidateModelId: 'diffusion/vit/exact-weight', expectedObservation: 'a'.repeat(64),
    operationId: 'c3f7d104-1234-4321-abcd-bbbbbbbbbbbb',
    acceptance: 'keep_existing_local_files', acceptStorageUpgrade: true };
  let outcome;
  const seen = [];
  harness.respondWith((channel, method, params) => {
    assert.equal(channel, 'api:call');
    seen.push(toPlainValue(validateApiCallPayload(method, params)));
    return outcome;
  });
  for (const status of ['not_applicable', 'existing_local_candidate', 'missing_files', 'ambiguous_candidates',
    'busy', 'stale_observation', 'unsupported_history', 'invalid_metadata', 'unavailable_capability',
    'publication_uncertain', 'resolved']) {
    outcome = { status, downloadId: request.downloadId, attemptId: null, originalDestination: null,
      resolutionRequest: null, candidates: [], requiresFormatUpgrade: true, message: status };
    assert.deepEqual(toPlainValue(await harness.api.inspect_retained_download(request.downloadId)), outcome);
    assert.deepEqual(toPlainValue(await harness.api.resolve_retained_download(request)), outcome);
  }
  assert.deepEqual(seen[1], { method: 'resolve_retained_download', params: request });
  const count = seen.length;
  assert.throws(() => harness.api.resolve_retained_download({ ...request, acceptance: 'trust_upstream' }));
  assert.throws(() => harness.api.resolve_retained_download({ ...request, root: '/untrusted' }));
  assert.equal(seen.length, count);
  outcome = { ...outcome, status: 'invented_success' };
  await assert.rejects(harness.api.inspect_retained_download(request.downloadId));
});

test('update streams deliver decoded payloads and report undeliverable ones', () => {
  const harness = loadCompiledPreload();
  const delivered = [];
  const errors = [];
  const feed = {cursor:'serving:4', events:[{cursor:'serving:4', event_kind:'load_failed', model_id:'llm/example/model', provider:'llama_cpp'}], stale_cursor:false, snapshot_required:false};
  const unsubscribe = harness.api.onServingStatusUpdate((value) => delivered.push(toPlainValue(value)), (message) => errors.push(message));
  harness.emit('serving-status:update', feed);
  assert.deepEqual(delivered, [feed]);

  harness.emit('serving-status:update', {...feed, events:[{...feed.events[0], event_kind:'model_evicted'}]});
  harness.emit('serving-status:update', {...feed, extra:true});
  harness.emit('serving-status:error', {message:'Serving status stream ended'});
  harness.emit('serving-status:error', {message:''});
  assert.equal(delivered.length, 1, 'undeliverable payloads never reach the callback');
  assert.deepEqual(errors, [
    'Desktop contract invalid for serving-status update: Invalid desktop contract payload at /events/0/event_kind: must be equal to one of the allowed values.',
    'Desktop contract invalid for serving-status update: Invalid desktop contract payload at /: unexpected field "extra".',
    'Serving status stream ended',
    'Desktop contract invalid for serving-status error update: Invalid desktop contract payload at /message: must NOT have fewer than 1 characters.',
  ]);
  unsubscribe();
  harness.emit('serving-status:update', feed);
  assert.equal(delivered.length, 1);

  const libraryErrors = [];
  harness.api.onModelLibraryUpdate(() => assert.fail('invalid notification delivered'), (message) => libraryErrors.push(message));
  harness.emit('model-library:update', {cursor:'model-library-updates:1', stale_cursor:false});
  assert.equal(libraryErrors.length, 1);
  assert.match(libraryErrors[0], /^Desktop contract invalid for model-library update: /);
});

test('every update stream reports transport loss and refused subscribe or unsubscribe to onError', async () => {
  const streams = [
    ['model-library', 'onModelLibraryUpdate'],
    ['model-download', 'onModelDownloadUpdate'],
    ['runtime-profile', 'onRuntimeProfileUpdate'],
    ['serving-status', 'onServingStatusUpdate'],
    ['status-telemetry', 'onStatusTelemetryUpdate'],
    ['connector', 'onConnectorUpdate'],
    ['remote-provider', 'onRemoteProviderUpdate'],
  ];
  for (const [stream, subscribe] of streams) {
    const harness = loadCompiledPreload();
    harness.respondWith((channel) => Promise.reject(new Error(`${channel} refused`)));
    const errors = [];
    const unsubscribe = harness.api[subscribe](() => assert.fail('no payload was sent'), (message) => errors.push(message));
    await new Promise((resolve) => setImmediate(resolve));
    harness.emit(`${stream}:error`, { message: `${stream} stream ended` });
    harness.emit(`${stream}:error`, { message: 'x', extra: true });
    assert.deepEqual(errors.slice(0, 2), [`${stream}:subscribe refused`, `${stream} stream ended`],
      `${stream} errors reach onError`);
    assert.match(errors.at(-1), new RegExp(`^Desktop contract invalid for ${stream} error update: `));
    assert.deepEqual(harness.invocations.map(([channel]) => channel), [`${stream}:subscribe`],
      `${stream} is counted by main like every other stream`);
    unsubscribe();
    harness.emit(`${stream}:error`, { message: 'after unsubscribe' });
    assert.ok(!errors.includes('after unsubscribe'), `${stream} error listener is removed`);
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(harness.invocations.map(([channel]) => channel), [`${stream}:subscribe`, `${stream}:unsubscribe`]);
    assert.equal(errors.at(-1), `${stream}:unsubscribe refused`, `a refused ${stream} unsubscribe is not swallowed`);
  }
});

test('every update-stream subscribe and unsubscribe carries the page identity of its document', async () => {
  const pageOf = (harness) => {
    const pages = new Set(harness.invocations.map(([, page]) => page));
    assert.equal(pages.size, 1, 'one document sends one page identity');
    const [page] = pages;
    assert.match(page, /^[0-9a-f]{32}$/);
    return page;
  };
  const first = loadCompiledPreload();
  first.respondWith(undefined);
  const unsubscribers = [
    first.api.onModelLibraryUpdate(() => {}, () => {}),
    first.api.onModelDownloadUpdate(() => {}, () => {}),
    first.api.onRuntimeProfileUpdate(() => {}, () => {}),
    first.api.onServingStatusUpdate(() => {}, () => {}),
    first.api.onStatusTelemetryUpdate(() => {}, () => {}),
  ];
  for (const unsubscribe of unsubscribers) unsubscribe();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(first.invocations.length, 10);
  const firstPage = pageOf(first);

  // A reload evaluates preload again: the new document has its own identity.
  const reloaded = loadCompiledPreload();
  reloaded.respondWith(undefined);
  reloaded.api.onModelLibraryUpdate(() => {}, () => {});
  assert.notEqual(pageOf(reloaded), firstPage);
});
