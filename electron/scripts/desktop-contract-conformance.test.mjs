import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { fileURLToPath, URL } from 'node:url';
import test from 'node:test';
import { build } from 'esbuild';

const fixturePath = process.env.PUMAS_DESKTOP_CONTRACT_FIXTURES;
if (!fixturePath) throw new Error('Run this integration test through with-desktop-contract-fixtures.mjs.');
const fixtures = JSON.parse(await readFile(fixturePath, 'utf8'));
const compiled = await build({entryPoints:[fileURLToPath(new URL('../../packages/desktop-contract/generated/desktop-contract.js', import.meta.url))], bundle:true, format:'esm', platform:'browser', write:false});
const contract = await import(`data:text/javascript;base64,${Buffer.from(compiled.outputFiles[0].text).toString('base64')}`);

test('router synchronization metadata preserves producer states and rejects malformed observations', () => {
  const samples = fixtures.router_profile_sync_statuses;
  assert.ok(Array.isArray(samples) && samples.length >= 3);
  for (const value of samples) {
    const result = contract.decodeRouterProfileSyncStatus(value);
    assert.equal(result.status, 'valid');
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), value);
  }
  const valid = samples[0];
  const { last_error: omitted, ...withoutError } = valid;
  assert.ok(omitted === null || typeof omitted === 'string');
  for (const value of [null, {}, withoutError,
    { ...valid, observation_state: 'ready' },
    { ...valid, observation_state: 'current', catalog_state: 'uncertain' },
    { ...valid, catalog_state: true },
    { ...valid, generation: -1 },
    { ...valid, generation: 1.5 },
    { ...valid, generation: Number.MAX_SAFE_INTEGER + 1 },
    { ...valid, pending_model_ids: [42] },
    { ...valid, last_error: false },
    { ...valid, extra: true }]) {
    assert.equal(contract.decodeRouterProfileSyncStatus(value).status, 'invalid', JSON.stringify(value));
  }
});

test('installation-start admission and discriminated outcomes match Rust', () => {
  for (const probe of fixtures.install_version_request_probes) {
    const result = contract.decodeInstallVersionParams(probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  for (const key of ['install_version_started', 'install_version_failed', 'install_version_no_manager']) {
    const result = contract.decodeInstallVersionOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, {success:true}, {success:false},
    {success:true,error:'wrong'}, {success:false,message:'wrong'},
    {success:'true',message:'started'}, {success:true,message:42},
    {success:false,error:42}, {success:true,message:'started',result:true}]) {
    assert.equal(contract.decodeInstallVersionOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('dependency-check admission and outcomes match Rust', () => {
  for (const probe of fixtures.check_version_dependencies_request_probes) {
    const result = contract.decodeCheckVersionDependenciesParams(probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  for (const key of ['check_version_dependencies_null', 'check_version_dependencies_populated']) {
    const result = contract.decodeCheckVersionDependenciesOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const valid = fixtures.check_version_dependencies_populated;
  for (const value of [null, true, false, {}, { success: false },
    { success: true },
    { success: true, dependencies: { installed: [42], missing: [], requirementsFile: null } },
    { success: true, dependencies: { installed: [], missing: ['numpy'], requirementsFile: 42 } },
    { success: true, dependencies: valid.dependencies, extra: true },
    { success: true, dependencies: { ...valid.dependencies, requirements_file: 'legacy' } }]) {
    assert.equal(contract.decodeCheckVersionDependenciesOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('release-dependency admission and outcomes match Rust', () => {
  for (const probe of fixtures.get_release_dependencies_request_probes) {
    const result = contract.decodeGetReleaseDependenciesParams(probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  for (const key of ['get_release_dependencies_empty', 'get_release_dependencies_populated']) {
    const result = contract.decodeGetReleaseDependenciesOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const valid = fixtures.get_release_dependencies_populated;
  for (const value of [null, true, false, {}, { success: false },
    { success: true }, { success: true, dependencies: null },
    { success: true, dependencies: {} }, { success: true, dependencies: [42] },
    { success: true, dependencies: valid.dependencies, extra: true }]) {
    assert.equal(contract.decodeGetReleaseDependenciesOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('dependency-installation admission and outcomes match Rust', () => {
  for (const probe of fixtures.install_version_dependencies_request_probes) {
    const result = contract.decodeInstallVersionDependenciesParams(probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  for (const key of ['install_version_dependencies_true', 'install_version_dependencies_false']) {
    const result = contract.decodeInstallVersionDependenciesOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null }, { success: 1 },
    { success: 'true' }, { success: true, error: 'invented' },
    { success: false, result: false }]) {
    assert.equal(contract.decodeInstallVersionDependenciesOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('default-selection request admission matches Rust and response preserves exact booleans', () => {
  for (const probe of fixtures.set_default_version_request_probes) {
    const result = contract.decodeSetDefaultVersionParams(probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  for (const key of ['set_default_version_true', 'set_default_version_false']) {
    const result = contract.decodeSetDefaultVersionOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null }, { success: 1 },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    assert.equal(contract.decodeSetDefaultVersionOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('runtime-switch decoding preserves exact confirmation booleans', () => {
  for (const probe of fixtures.switch_version_request_probes) {
    const result = contract.decodeSwitchVersionParams(probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  for (const key of ['switch_version_true', 'switch_version_false']) {
    const result = contract.decodeSwitchVersionOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null }, { success: 1 },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    assert.equal(contract.decodeSwitchVersionOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('runtime-launch admission and outcomes match Rust', () => {
  for (const probe of fixtures.runtime_launch_request_probes) {
    const value = probe.omitted ? {} : probe.params;
    const result = contract.decodeRuntimeLaunchParams(value);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), {});
  }
  for (const key of ['runtime_launch_omitted', 'runtime_launch_not_ready',
    'runtime_launch_ready', 'runtime_launch_failed']) {
    const result = contract.decodeRuntimeLaunchOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null },
    { success: true, error: null }, { success: true, log_path: null },
    { success: true, ready: null }, { success: 'true' },
    { success: true, extra: true }]) {
    assert.equal(contract.decodeRuntimeLaunchOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('runtime-stop admission and outcomes match Rust', () => {
  for (const probe of fixtures.runtime_launch_request_probes) {
    const value = probe.omitted ? {} : probe.params;
    const result = contract.decodeRuntimeLaunchParams(value);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), {});
  }
  for (const key of ['runtime_stop_true', 'runtime_stop_false']) {
    const result = contract.decodeRuntimeStopOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null },
    { success: 'true' }, { success: true, error: 'invented' }]) {
    assert.equal(contract.decodeRuntimeStopOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('runtime-removal decoding preserves exact confirmation booleans', () => {
  for (const key of ['remove_version_true', 'remove_version_false']) {
    const result = contract.decodeRemoveVersionOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null }, { success: 1 },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    assert.equal(contract.decodeRemoveVersionOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('installation-cancellation decoding preserves exact confirmation booleans', () => {
  for (const key of ['cancel_installation_true', 'cancel_installation_false']) {
    const result = contract.decodeCancelInstallationOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const value of [null, true, false, {}, { success: null }, { success: 1 },
    { success: true, error: 'invented' }, { success: false, result: false }]) {
    assert.equal(contract.decodeCancelInstallationOutcome(value).status, 'invalid', JSON.stringify(value));
  }
});

test('installation-progress decoding preserves nullable producer snapshots and camelCase facts', () => {
  for (const key of ['installation_progress_populated', 'installation_progress_null',
    'installation_progress_no_manager', 'installation_progress_success', 'installation_progress_failure']) {
    const result = contract.decodeInstallationProgressOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const valid = fixtures.installation_progress_populated;
  assert.equal(contract.decodeInstallationProgressOutcome({ ...valid, stageProgress: 125.5 }).status, 'valid');
  for (const patch of [{ tag: undefined }, { tag: null }, { startedAt: null }, { stage: null },
    { downloadedBytes: null }, { completedDependencies: null }, { completedItems: null },
    { startedAt: 42 }, { stage: 'unknown' },
    { stageProgress: '1' }, { totalSize: -1 }, { downloadedBytes: Number.MAX_SAFE_INTEGER + 1 },
    { completedItems: [{ name: 'x', type: 'package', size: null }] },
    { completedItems: [{ name: 'x', type: 'package', size: -1, completedAt: 'done' }] },
    { success: 'true' }, { completed_at: 'old-wire' }, { extra: true }]) {
    assert.equal(contract.decodeInstallationProgressOutcome({ ...valid, ...patch }).status, 'invalid', JSON.stringify(patch));
  }
  for (const value of [[], {}, { success: true, progress: valid }]) {
    assert.equal(contract.decodeInstallationProgressOutcome(value).status, 'invalid');
  }
});

test('comprehensive status preserves producer snapshots and rejects malformed nested facts', () => {
  for (const key of ['version_status', 'version_status_empty', 'version_status_no_manager']) {
    const result = contract.decodeVersionStatusOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const valid = fixtures.version_status;
  const specialKeys = JSON.parse('{"__proto__":{"isActive":false,"dependencies":{"installed":[" exact λ ","dup","dup"],"missing":[]}},"constructor":{"isActive":true,"dependencies":{"installed":[],"missing":[""]}},"":{"isActive":false,"dependencies":{"installed":[],"missing":[]}}}');
  const boundary = { success: true, status: { installedCount: Number.MAX_SAFE_INTEGER, activeVersion: '', defaultVersion: ' exact λ ', versions: specialKeys } };
  const decodedBoundary = contract.decodeVersionStatusOutcome(boundary);
  assert.equal(decodedBoundary.status, 'valid');
  assert.deepEqual(JSON.parse(JSON.stringify(decodedBoundary.value)), boundary);

  const invalidStatuses = [null, {}, [],
    ...[-1, 0.5, Number.MAX_SAFE_INTEGER + 1, '1'].map(installedCount => ({ ...valid.status, installedCount })),
    ...[undefined, 42, []].map(activeVersion => ({ ...valid.status, activeVersion })),
    ...[undefined, false].map(defaultVersion => ({ ...valid.status, defaultVersion })),
    ...[null, [], { tag: null }, { tag: { isActive: 'true', dependencies: { installed: [], missing: [] } } },
      { tag: { isActive: true, dependencies: { installed: ['ok', 42], missing: [] } } },
      { tag: { isActive: true, dependencies: { installed: [] } } },
      { tag: { isActive: true, dependencies: { installed: [], missing: [], extra: true } } },
      { tag: { isActive: true, dependencies: { installed: [], missing: [] }, extra: true } },
    ].map(versions => ({ ...valid.status, versions })),
    { ...valid.status, extra: true },
  ];
  for (const status of invalidStatuses) {
    assert.equal(contract.decodeVersionStatusOutcome({ success: true, status }).status, 'invalid', JSON.stringify(status));
  }
  for (const patch of [{ status: undefined }, { success: false }, { extra: true }, { error: 'bad' }]) {
    assert.equal(contract.decodeVersionStatusOutcome({ ...valid, ...patch }).status, 'invalid');
  }
});

test('version-info decoding preserves actual null-only facts and rejects invented metadata', () => {
  for (const key of ['version_info_installed', 'version_info_uninstalled']) {
    const result = contract.decodeVersionInfoOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const valid = fixtures.version_info_installed;
  for (const patch of [{ tag: undefined }, { tag: 42 }, { installed: 'true' },
    { size: undefined }, { size: 0 }, { path: '/invented' }]) {
    assert.equal(contract.decodeVersionInfoOutcome({ success: true, info: { ...valid.info, ...patch } }).status, 'invalid', JSON.stringify(patch));
  }
  for (const patch of [{ info: null }, { success: false }, { extra: true }, { error: 'bad' }]) {
    assert.equal(contract.decodeVersionInfoOutcome({ ...valid, ...patch }).status, 'invalid');
  }
});

test('installation-validation decoding preserves raw mutation results and rejects false envelopes', () => {
  for (const key of ['validate_installations_populated', 'validate_installations_empty', 'validate_installations_no_manager']) {
    const result = contract.decodeValidateInstallationsOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const valid = fixtures.validate_installations_populated;
  const boundary = { ...valid, valid_count: Number.MAX_SAFE_INTEGER };
  assert.equal(contract.decodeValidateInstallationsOutcome(boundary).status, 'valid');
  for (const patch of [{ removed_tags: undefined }, { removed_tags: ['ok', 42] },
    { orphaned_dirs: null }, { orphaned_dirs: ['/ok', {}] }, { valid_count: -1 },
    { valid_count: 0.5 }, { valid_count: Number.MAX_SAFE_INTEGER + 1 }, { extra: true }]) {
    assert.equal(contract.decodeValidateInstallationsOutcome({ ...valid, ...patch }).status, 'invalid', JSON.stringify(patch));
  }
  for (const value of [null, [], {}, { success: true, result: valid }]) {
    assert.equal(contract.decodeValidateInstallationsOutcome(value).status, 'invalid');
  }
});

test('selected-version decoding preserves producer text and empty absence', () => {
  for (const key of ['selected_version', 'selected_version_empty']) {
    const result = contract.decodeSelectedVersionOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const patch of [{ version: null }, { version: undefined }, { version: [] },
    { version: 42 }, { success: false }, { extra: true }]) {
    assert.equal(contract.decodeSelectedVersionOutcome({ ...fixtures.selected_version, ...patch }).status, 'invalid');
  }
});

test('installed-list decoding preserves actual tags and rejects malformed success payloads', () => {
  for (const key of ['installed_versions', 'installed_versions_empty']) {
    const result = contract.decodeInstalledVersionsOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const patch of [{ success: false }, { versions: null }, { versions: ['valid', {}] },
    { versions: undefined }, { extra: true }]) {
    assert.equal(contract.decodeInstalledVersionsOutcome({ ...fixtures.installed_versions, ...patch }).status, 'invalid');
  }
});

test('runtime-provider discovery decodes producer descriptors and rejects malformed ones', () => {
  for (const key of ['runtime_providers', 'runtime_providers_empty']) {
    const result = contract.decodeRuntimeProvidersOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const onnx = fixtures.runtime_providers.providers.find((entry) => entry.provider === 'onnx_runtime');
  assert.equal(onnx.app_id, 'onnx-runtime');
  assert.ok(onnx.device_modes.includes('gpu'));
  // Names, mode labels and engine images come from the plugin manifests.
  assert.equal(onnx.display_name, 'ONNX Runtime');
  assert.equal(onnx.engine_image, 'onnx-runtime-icon.svg');
  assert.deepEqual(onnx.provider_mode_labels, [{ provider_mode: 'onnx_serve', label: 'Serve' }]);
  for (const provider of fixtures.runtime_providers.providers) {
    assert.deepEqual(provider.provider_mode_labels.map((entry) => entry.provider_mode), provider.provider_modes);
  }
  const trellis = fixtures.runtime_providers.providers.find((entry) => entry.provider === 'trellis_cpp');
  assert.equal(Object.hasOwn(trellis, 'engine_image'), false);
  // A plugin names a dark-theme image only when its mark needs one.
  assert.equal(Object.hasOwn(onnx, 'engine_image_dark'), false);
  const strata = fixtures.runtime_providers.providers.find((entry) => entry.provider === 'strata');
  assert.equal(strata.engine_image, 'strata-icon.svg');
  assert.equal(strata.engine_image_dark, 'strata-icon-dark.svg');
  const [first] = fixtures.runtime_providers.providers;
  for (const patch of [{ provider: 'unknown_runtime' }, { app_id: 42 }, { version_managed: 'yes' },
    { device_modes: ['warp_drive'] }, { provider_modes: null }, { extra: true }, { display_name: null },
    { engine_image: 7 }, { engine_image_dark: false }, { provider_mode_labels: [{ provider_mode: 'warp_drive', label: 'Warp' }] }]) {
    const providers = [{ ...first, ...patch }];
    assert.equal(contract.decodeRuntimeProvidersOutcome({ ...fixtures.runtime_providers, providers }).status, 'invalid');
  }
  for (const patch of [{ success: false }, { providers: null }, { extra: true }]) {
    assert.equal(contract.decodeRuntimeProvidersOutcome({ ...fixtures.runtime_providers, ...patch }).status, 'invalid');
  }
});

test('runtime installs decode producer entries and reject malformed ones', () => {
  for (const key of ['runtime_installs', 'runtime_installs_empty']) {
    const result = contract.decodeRuntimeInstallsOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const installs = fixtures.runtime_installs.installs;
  assert.deepEqual(installs.map((install) => install.app_id), ['llama-cpp', 'torch']);
  assert.equal(installs[0].progress.tag, installs[0].tag);
  assert.equal(installs[1].progress, null);
  const [first] = installs;
  for (const patch of [{ app_id: 42 }, { tag: null }, { progress: undefined }, { progress: { tag: 'x' } },
    { extra: true }]) {
    const entries = [{ ...first, ...patch }];
    assert.equal(contract.decodeRuntimeInstallsOutcome({ ...fixtures.runtime_installs, installs: entries }).status, 'invalid');
  }
  for (const patch of [{ success: false }, { installs: null }, { failures: null }, { failures: undefined },
    { extra: true }]) {
    assert.equal(contract.decodeRuntimeInstallsOutcome({ ...fixtures.runtime_installs, ...patch }).status, 'invalid');
  }
  const failures = fixtures.runtime_installs.failures;
  assert.deepEqual(failures.map((failure) => failure.app_id), ['basalt', 'sd-cpp']);
  for (const patch of [{ app_id: null }, { tag: 7 }, { started_at: undefined }, { error: null }, { extra: true }]) {
    const entries = [{ ...failures[0], ...patch }];
    assert.equal(contract.decodeRuntimeInstallsOutcome({ ...fixtures.runtime_installs, failures: entries }).status, 'invalid');
  }
});

test('runtime install failure dismissals decode producer replies and requests', () => {
  for (const key of ['runtime_install_failure_dismissed', 'runtime_install_failure_not_kept']) {
    const result = contract.decodeDismissRuntimeInstallFailureOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  assert.match(fixtures.runtime_install_failure_not_kept.reason, /keeps no failed install/);
  for (const patch of [{ success: false }, { dismissed: 'yes' }, { reason: 3 }, { extra: true }]) {
    assert.equal(
      contract.decodeDismissRuntimeInstallFailureOutcome({ ...fixtures.runtime_install_failure_dismissed, ...patch }).status,
      'invalid'
    );
  }
  const request = { app_id: 'llama-cpp', started_at: '2026-12-22T10:00:00+00:00' };
  assert.equal(contract.decodeDismissRuntimeInstallFailureParams(request).status, 'valid');
  for (const patch of [{ app_id: undefined }, { started_at: 9 }, { extra: true }, { app_id: '' }, { started_at: '' },
    { started_at: 'x'.repeat(4097) }]) {
    assert.equal(contract.decodeDismissRuntimeInstallFailureParams({ ...request, ...patch }).status, 'invalid');
  }
});

test('model run options decode producer verdicts and placements and reject malformed ones', () => {
  for (const key of ['model_run_options', 'model_run_options_unsampled']) {
    const result = contract.decodeModelRunOptionsOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const { options } = fixtures.model_run_options;
  const onnx = options.providers.find((entry) => entry.provider === 'onnx_runtime');
  assert.equal(onnx.runnable, false);
  assert.equal(onnx.refusal.code, 'invalid_format');
  assert.ok(options.providers.find((entry) => entry.provider === 'llama_cpp').runnable);
  const [first] = options.providers;
  for (const patch of [{ runnable: 'yes' }, { refusal: 'no' }, { provider: 'warp' },
    { placements: [{ device_mode: 'gpu', vram_bytes: 1, ram_bytes: 0, fit: 'maybe' }] }, { extra: true }]) {
    const providers = [{ ...first, ...patch }];
    const value = { ...fixtures.model_run_options, options: { ...options, providers } };
    assert.equal(contract.decodeModelRunOptionsOutcome(value).status, 'invalid');
  }
  for (const patch of [{ estimate: { bytes: 1, basis: 'guess' } }, { memory: null }, { extra: true }]) {
    const value = { ...fixtures.model_run_options, options: { ...options, ...patch } };
    assert.equal(contract.decodeModelRunOptionsOutcome(value).status, 'invalid');
  }
});

test('cache-status decoding preserves actual full and compact snapshots without partial mixtures', () => {
  for (const key of ['github_cache_status_populated', 'github_cache_status_empty', 'github_cache_status_fetching', 'github_cache_status_refresh_failed', 'github_cache_status_no_manager']) {
    const result = contract.decodeGithubCacheStatusOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  for (const patch of [{ has_cache: 'true' }, { hasCache: true }, { age_seconds: undefined },
    { last_fetched: undefined }, { releases_count: undefined }, { last_fetched: [] },
    { age_seconds: -1 }, { age_seconds: 9007199254740992 }, { releases_count: 4294967296 }]) {
    assert.equal(contract.decodeGithubCacheStatusOutcome({ ...fixtures.github_cache_status_populated, ...patch }).status, 'invalid', JSON.stringify(patch));
  }
  for (const patch of [{ has_cache: true }, { is_valid: true }, { is_fetching: true }, { age_seconds: null }]) {
    assert.equal(contract.decodeGithubCacheStatusOutcome({ ...fixtures.github_cache_status_no_manager, ...patch }).status, 'invalid');
  }
});

test('available-version decoding preserves actual camelCase/null facts and rejects invented or unsafe shapes', () => {
  for (const key of ['available_versions', 'available_versions_empty', 'available_versions_cached', 'available_versions_cached_rate_limited', 'available_versions_refreshing', 'available_versions_rate_limited', 'available_versions_rate_limited_unknown']) {
    const result = contract.decodeAvailableVersionsOutcome(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
  }
  const release = fixtures.available_versions.versions[0];
  for (const patch of [{ tagName: undefined }, { tag_name: 'old' }, { body: undefined }, { body: 42 },
    { assets: null }, { assets: [{ name: 'x', size: -1, downloadUrl: 'url' }] },
    { totalSize: 9007199254740992 }, { archiveSize: -1 }, { installing: 'false' }]) {
    assert.equal(contract.decodeAvailableVersionsOutcome({ success: true, versions: [{ ...release, ...patch }] }).status, 'invalid', JSON.stringify(patch));
  }
  for (const patch of [{ versions: [] }, { retry_after_secs: undefined }, { retry_after_secs: 9007199254740992 },
    { retry_after_secs: -1 }, { rate_limited: false }, { success: true }]) {
    assert.equal(contract.decodeAvailableVersionsOutcome({ ...fixtures.available_versions_rate_limited, ...patch }).status, 'invalid');
  }
  for (const patch of [{ refresh_pending: undefined }, { refresh_pending: 'false' }]) {
    assert.equal(contract.decodeAvailableVersionsOutcome({ ...fixtures.available_versions_cached, ...patch }).status, 'invalid', JSON.stringify(patch));
  }
  const failure = fixtures.available_versions_cached_rate_limited.refresh_failure;
  for (const patch of [{ rate_limited: undefined }, { rate_limited: 'true' }, { retry_after_secs: undefined },
    { retry_after_secs: -1 }, { retry_after_secs: 9007199254740992 }]) {
    const refreshFailure = { ...failure, ...patch };
    assert.equal(contract.decodeAvailableVersionsOutcome({ ...fixtures.available_versions_cached_rate_limited, refresh_failure: refreshFailure }).status, 'invalid', JSON.stringify(patch));
  }
});

test('mutation response decoding preserves producer confirmations and rejects contradictory payloads', () => {
  for (const [key, decode] of [
    ['update_inference_settings', contract.decodeUpdateInferenceSettingsOutcome],
    ['update_model_notes_text', contract.decodeUpdateModelNotesOutcome],
    ['update_model_notes_clear', contract.decodeUpdateModelNotesOutcome],
    ['update_model_notes_missing', contract.decodeUpdateModelNotesOutcome],
    ['set_model_category_decision', contract.decodeModelCategoryOutcome],
  ]) {
    const value = fixtures[key];
    assert.equal(decode(value).status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(decode(value).value)), value);
    for (const patch of [{ success: null }, { model_id: null }, { extra: true }]) {
      assert.equal(decode({ ...value, ...patch }).status, 'invalid', `${key} ${JSON.stringify(patch)}`);
    }
  }
  for (const patch of [{ notes: null }, { notes: [] }, { error: 'contradiction' }, { success: false }]) {
    assert.equal(contract.decodeUpdateModelNotesOutcome({ ...fixtures.update_model_notes_text, ...patch }).status, 'invalid');
  }
  assert.equal(contract.decodeUpdateModelNotesOutcome({ ...fixtures.update_model_notes_missing, notes: 'contradiction' }).status, 'invalid');
  assert.equal(contract.decodeUpdateInferenceSettingsOutcome({ ...fixtures.update_inference_settings, success: false }).status, 'invalid');
  for (const patch of [{ category: 'text-classification' }, { category: null }, { success: false }, { model_id: '' }]) {
    assert.equal(contract.decodeModelCategoryOutcome({ ...fixtures.set_model_category_decision, ...patch }).status, 'invalid', JSON.stringify(patch));
  }
});

test('library volume replies decode exactly, refusals in band', () => {
  for (const [key, decode] of [
    ['library_volumes_report', contract.decodeLibraryVolumesOutcome],
    ['register_library_volume_registered', contract.decodeRegisterLibraryVolumeOutcome],
    ['register_library_volume_refused', contract.decodeRegisterLibraryVolumeOutcome],
    ['check_library_volume_ready', contract.decodeCheckLibraryVolumeOutcome],
    ['check_library_volume_refused', contract.decodeCheckLibraryVolumeOutcome],
    ['unregister_library_volume_refused', contract.decodeUnregisterLibraryVolumeOutcome],
    ['move_model_to_volume_accepted', contract.decodeModelMoveRequestOutcome],
    ['move_model_to_volume_refused', contract.decodeModelMoveRequestOutcome],
    ['forget_library_volume_needs_confirmation', contract.decodeForgetLibraryVolumeOutcome],
    ['forget_library_volume_forgotten', contract.decodeForgetLibraryVolumeOutcome],
    ['forget_library_volume_refused', contract.decodeForgetLibraryVolumeOutcome],
    ['check_unfinished_change_released', contract.decodeCheckUnfinishedChangeOutcome],
    ['check_unfinished_change_kept', contract.decodeCheckUnfinishedChangeOutcome],
    ['check_unfinished_change_none_left', contract.decodeCheckUnfinishedChangeOutcome],
    ['choose_library_volume_records_chosen', contract.decodeChooseLibraryVolumeRecordsOutcome],
    ['choose_library_volume_records_refused', contract.decodeChooseLibraryVolumeRecordsOutcome],
    ['open_found_library_volume_opened', contract.decodeOpenFoundLibraryVolumeOutcome],
    ['open_found_library_volume_refused', contract.decodeOpenFoundLibraryVolumeOutcome],
    ['dismiss_found_library_volume_recorded', contract.decodeDismissFoundLibraryVolumeOutcome],
    ['dismiss_found_library_volume_refused', contract.decodeDismissFoundLibraryVolumeOutcome],
  ]) {
    const value = fixtures[key];
    assert.ok(value, key);
    assert.equal(decode(value).status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(decode(value).value)), value);
    for (const patch of [{ success: null }, { result: null }]) {
      assert.equal(decode({ ...value, ...patch }).status, 'invalid', `${key} ${JSON.stringify(patch)}`);
    }
  }
  const refused = fixtures.move_model_to_volume_refused;
  assert.equal(refused.success, false);
  assert.equal(refused.result.code, 'insufficient_space');
  assert.ok(refused.result.reason.length > 0);
  const report = fixtures.library_volumes_report.report;
  assert.equal(contract.decodeLibraryVolumesOutcome({
    success: true, report: { ...report, volumes: [{ ...report.volumes[0], state: 'missing' }] },
  }).status, 'invalid');
});

test('notes mutation decoding agrees with actual Rust request admission', () => {
  const probes = fixtures.update_model_notes_request_probes;
  assert.ok(Array.isArray(probes) && probes.length > 0);
  for (const { params, accepted } of probes) {
    const result = contract.decodeUpdateModelNotesParams(params);
    assert.equal(result.status, accepted ? 'valid' : 'invalid', JSON.stringify(params));
    if (accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), params);
  }
});

test('settings mutation decoding agrees with actual Rust request admission', () => {
  const probes = fixtures.update_inference_settings_request_probes;
  assert.ok(Array.isArray(probes) && probes.length > 0);
  for (const { params, accepted } of probes) {
    const result = contract.decodeUpdateInferenceSettingsParams(params);
    assert.equal(result.status, accepted ? 'valid' : 'invalid', JSON.stringify(params));
    if (accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), params);
  }
});

test('library metadata decoding preserves actual producer optionality and nested JSON', () => {
  for (const name of ['library_model_metadata', 'library_model_metadata_empty', 'library_model_metadata_gguf']) {
    const result = contract.decodeLibraryModelMetadataOutcome(fixtures[name]);
    assert.equal(result.status, 'valid', name);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[name]);
  }
  const valid = fixtures.library_model_metadata;
  for (const patch of [
    { success: false }, { extra: true }, { model_id: 42 },
    { stored_metadata: null }, { stored_metadata: [] }, { effective_metadata: 'text' },
    { embedded_metadata: null }, { embedded_metadata: { file_type: 'gguf', metadata: 42 } },
    { embedded_metadata: { file_type: 'gguf' } }, { embedded_metadata: { metadata: {} } },
    { stored_metadata: { nested: [-9007199254740992] } },
    { primary_file: null }, { component_manifest: null },
    { component_manifest: [{ ...valid.component_manifest[0], state: 'unknown' }] },
  ]) assert.equal(contract.decodeLibraryModelMetadataOutcome({ ...valid, ...patch }).status, 'invalid', JSON.stringify(patch));
  for (const key of ['source_library', 'class_name']) {
    const incomplete = { ...valid.component_manifest[0] };
    delete incomplete[key];
    assert.equal(contract.decodeLibraryModelMetadataOutcome({ ...valid, component_manifest: [incomplete] }).status, 'invalid', key);
  }
});

test('inference settings preserve actual producer values and reject malformed nested facts', () => {
  for (const name of ['inference_settings', 'inference_settings_empty', 'inference_settings_applied']) {
    const result = contract.decodeInferenceSettingsOutcome(fixtures[name]);
    assert.equal(result.status, 'valid', name);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[name]);
  }
  const valid = fixtures.inference_settings;
  const first = valid.inference_settings[0];
  for (const patch of [
    { param_type: 'Float' }, { description: 42 }, { key: null },
    { constraints: { min: null, max: null } },
    { constraints: { min: '1', max: null, allowed_values: null } },
    { default: { nested: [-9007199254740992] } },
    { constraints: { min: null, max: null, allowed_values: [{ nested: 9007199254740992 }] } },
    { extra: true },
  ]) {
    assert.equal(contract.decodeInferenceSettingsOutcome({ ...valid, inference_settings: [{ ...first, ...patch }] }).status, 'invalid', JSON.stringify(patch));
  }
  for (const key of ['default', 'description', 'constraints']) {
    const incomplete = { ...first };
    delete incomplete[key];
    assert.equal(contract.decodeInferenceSettingsOutcome({ ...valid, inference_settings: [incomplete] }).status, 'invalid', key);
  }
  // Settings Pumas applies declare each runtime with a closed provider and refusal vocabulary.
  const applied = fixtures.inference_settings_applied;
  assert.equal(applied.applied_by_pumas, true);
  const declared = applied.inference_settings.find((setting) => setting.runtimes?.some((runtime) => !runtime.applied));
  assert.ok(declared, 'the applied fixture declares a runtime that does not take a setting');
  for (const runtime of [
    { provider: 'unknown_runtime', applied: true },
    { provider: 'ollama', applied: false, refusal: 'unlisted' },
    { provider: 'ollama', applied: 'yes' },
  ]) {
    assert.equal(
      contract.decodeInferenceSettingsOutcome({ ...applied, inference_settings: [{ ...declared, runtimes: [runtime] }] }).status,
      'invalid',
      JSON.stringify(runtime),
    );
  }
  const withoutOwner = { ...valid };
  delete withoutOwner.applied_by_pumas;
  assert.equal(contract.decodeInferenceSettingsOutcome(withoutOwner).status, 'invalid', 'applied_by_pumas');
});

test('HF download-details request decoding agrees with the actual Rust parser', () => {
  const probes = fixtures.hf_download_details_request_probes;
  assert.ok(Array.isArray(probes) && probes.length > 0);
  for (const { params, accepted } of probes) {
    const result = contract.decodeGetHfDownloadDetailsParams(params);
    assert.equal(result.status, accepted ? 'valid' : 'invalid', JSON.stringify(params));
    if (accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), params);
  }
});

test('HF download details preserve producer identities, groups and unknown sizes', () => {
  for (const name of ['hf_download_details_success', 'hf_download_details_empty', 'hf_download_details_failure']) {
    const result = contract.decodeHfDownloadDetailsOutcome(fixtures[name]);
    assert.equal(result.status, 'valid', name);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[name]);
    assert.ok(Object.isFrozen(result.value));
    if (result.value.success) assert.ok(Object.isFrozen(result.value.details.downloadOptions));
  }
});

test('HF download-details decoder rejects malformed nested facts and ambiguous outcomes', () => {
  const valid = fixtures.hf_download_details_success;
  const option = { quant: 'Q4_K_M', sizeBytes: null };
  for (const patch of [
    { repoId: 42 }, { totalSizeBytes: -1 }, { totalSizeBytes: 0.5 },
    { totalSizeBytes: 9007199254740992 }, { downloadOptions: null }, { extra: true },
    ...[{ sizeBytes: -1 }, { sizeBytes: 9007199254740992 }, { quant: 42 }, { extra: true },
      { fileGroup: { filenames: [123], shardCount: 1, label: 'weights' } },
      { fileGroup: { filenames: ['weights'], shardCount: -1, label: 'weights' } },
      { fileGroup: { filenames: ['weights'], shardCount: 4294967296, label: 'weights' } },
      { fileGroup: { filenames: ['weights'], shardCount: 1, label: 'weights', extra: true } },
    ].map(change => ({ downloadOptions: [{ ...option, ...change }] })),
  ]) assert.equal(contract.decodeHfDownloadDetailsOutcome({ ...valid, details: { ...valid.details, ...patch } }).status, 'invalid', JSON.stringify(patch));
  for (const response of [
    { success: true }, { success: false }, { ...valid, success: false },
    { ...valid, error: 'unexpected' }, { success: false, error: 42 },
  ]) assert.equal(contract.decodeHfDownloadDetailsOutcome(response).status, 'invalid');
  const missingSize = structuredClone(valid);
  delete missingSize.details.totalSizeBytes;
  assert.equal(contract.decodeHfDownloadDetailsOutcome(missingSize).status, 'invalid');
});

test('registered-link health preserves actual producer facts and rejects contradictory reports', () => {
  for (const name of ['link_health_healthy','link_health_degraded']) {
    const outcome = contract.decodeLinkHealthOutcome(fixtures[name]);
    assert.equal(outcome.status, 'valid', name);
    assert.equal(outcome.value.total_links, outcome.value.healthy_links + outcome.value.broken_links.length);
    assert.equal(Object.isFrozen(outcome.value.broken_links), true);
  }
  for (const change of [
    {status:'unknown'}, {success:false}, {error:'private failure'},
    {healthy_links:-1}, {total_links:9007199254740992}, {total_links:0.5},
    {total_links:99}, {status:'healthy'}, {broken_links:[42]}, {extra:true},
  ]) {
    assert.equal(contract.decodeLinkHealthOutcome({...fixtures.link_health_degraded,...change}).status, 'invalid', JSON.stringify(change));
  }
});

test('conversion reads preserve producer camelCase, nullable fields and complete enum vocabulary', () => {
  for (const response of fixtures.conversion_progress) {
    const decoded = contract.decodeConversionProgressResponse(response);
    assert.equal(decoded.status, 'valid');
    assert.deepEqual(JSON.parse(JSON.stringify(decoded.value)), response);
    assert.ok(Object.isFrozen(decoded.value.progress));
    assert.equal('conversion_id' in decoded.value.progress, false);
    assert.equal(typeof decoded.value.progress.conversionId, 'string');
    assert.equal('pipelineStepLabel' in decoded.value.progress, true);
  }
  assert.deepEqual(JSON.parse(JSON.stringify(contract.decodeConversionProgressResponse(fixtures.conversion_missing).value)), {success:true,progress:null});
  assert.deepEqual(JSON.parse(JSON.stringify(contract.decodeConversionListOutcome(fixtures.conversion_list).value)), fixtures.conversion_list);
});

test('conversion decoder rejects old field names and unsafe numeric evidence', () => {
  const valid = fixtures.conversion_progress[0];
  for (const patch of [{progress:-0.1},{progress:1.1},{bytesWritten:9007199254740992},
    {tensorsCompleted:-1},{tensorsTotal:0.5},{status:'unknown'},{direction:'unknown'},
    {conversion_id:'legacy'},{extra:true},{error:'x'.repeat(1025)},
  ]) assert.equal(contract.decodeConversionProgressResponse({...valid,progress:{...valid.progress,...patch}}).status, 'invalid');
  // A failed conversion carries its public reason.
  assert.equal(contract.decodeConversionProgressResponse({...valid,progress:{...valid.progress,error:'Disk full writing model.gguf'}}).status, 'valid');
  const missingNull = structuredClone(valid);
  delete missingNull.progress.currentTensor;
  assert.equal(contract.decodeConversionProgressResponse(missingNull).status, 'invalid');
  assert.equal(contract.decodeConversionProgressResponse({success:false,progress:null}).status, 'invalid');
  assert.equal(contract.decodeConversionListOutcome({success:true,conversions:[{...valid.progress,progress:2}]}).status, 'invalid');
});

test('setup snapshots preserve all producer states, identities and explicit idle', () => {
  for (const [name,decode] of [['conversion_setup_started',contract.decodeConversionSetupStartedOutcome],['conversion_setup_status',contract.decodeConversionSetupStatusOutcome]]) {
    for (const response of fixtures[name]) {
      const result = decode(response);
      assert.equal(result.status, 'valid');
      assert.deepEqual(JSON.parse(JSON.stringify(result.value)), response);
      assert.equal(Object.isFrozen(result.value.setup), true);
      // A failed setup reports the producer's reason unchanged.
      if (response.setup?.status === 'failed') assert.equal(result.value.setup.error, response.setup.error);
    }
  }
  assert.deepEqual(JSON.parse(JSON.stringify(contract.decodeConversionSetupStatusOutcome(fixtures.conversion_setup_idle).value)), {success:true,setup:null});
  assert.equal(contract.decodeConversionSetupStartedOutcome(fixtures.conversion_setup_idle).status, 'invalid');
});

test('setup decoders reject contradictory status, malformed identity and unbounded reasons', () => {
  const active = fixtures.conversion_setup_started[0];
  for (const patch of [{operationId:''}, {operationId:'old-id'}, {operationId:active.setup.operationId.toUpperCase()},
    {operationId:`${active.setup.operationId}\n`}, {operation_id:active.setup.operationId}, {status:'ready'},
    {status:'failed',error:null}, {error:'Setup failed while installing a dependency.'},
    {status:'failed',error:'x'.repeat(1025)}, {extra:true},
  ]) assert.equal(contract.decodeConversionSetupStartedOutcome({...active,setup:{...active.setup,...patch}}).status, 'invalid');
  // A failed setup with a bounded reason is valid.
  assert.equal(contract.decodeConversionSetupStartedOutcome({...active,setup:{...active.setup,status:'failed',error:'pip exited with status 1'}}).status, 'valid');
  const missing = structuredClone(active);
  delete missing.setup.error;
  assert.equal(contract.decodeConversionSetupStartedOutcome(missing).status, 'invalid');
  assert.equal(contract.decodeConversionSetupStatusOutcome({success:false,setup:null}).status, 'invalid');
  for (const params of [{}, {expected_previous_operation_id:null}, {expected_previous_operation_id:active.setup.operationId}]) {
    assert.equal(contract.decodeStartConversionSetupParams(params).status, 'valid');
  }
  for (const params of [{force:true}, {expectedPreviousOperationId:active.setup.operationId}, {expected_previous_operation_id:''}, {expected_previous_operation_id:42}]) {
    assert.equal(contract.decodeStartConversionSetupParams(params).status, 'invalid');
  }
});

test('backend setup request decoders preserve the actual RPC parser contract', () => {
  const probes = fixtures.backend_setup_request_probes;
  assert.ok(Array.isArray(probes) && probes.length > 0);
  for (const {method, params, accepted} of probes) {
    assert.ok(['start_backend_setup', 'get_backend_setup'].includes(method));
    const decode = method === 'start_backend_setup'
      ? contract.decodeStartBackendSetupParams
      : contract.decodeGetBackendSetupParams;
    const result = decode(params);
    assert.equal(result.status, accepted ? 'valid' : 'invalid', JSON.stringify({method,params}));
    if (accepted) {
      assert.deepEqual(JSON.parse(JSON.stringify(result.value)), params);
      assert.ok(Object.isFrozen(result.value));
    }
  }
});

test('conversion operation outcomes preserve producer readiness, cancellation and quant metadata', () => {
  const pairs = [
    ['conversion_started',contract.decodeConversionStartedOutcome],
    ['conversion_setup_success',contract.decodeSuccessOutcome],
    ['conversion_quant_types',contract.decodeSupportedQuantTypesOutcome],
    ['conversion_quant_types_nullable_backend',contract.decodeSupportedQuantTypesOutcome],
    ['conversion_backend_status',contract.decodeBackendStatusOutcome],
  ];
  for (const [name,decode] of pairs) {
    const result = decode(fixtures[name]);
    assert.equal(result.status,'valid',name);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)),fixtures[name]);
  }
  for (const result of fixtures.conversion_cancelled) assert.equal(contract.decodeConversionCancelledOutcome(result).value.cancelled,result.cancelled);
  for (const result of fixtures.conversion_environment) assert.equal(contract.decodeConversionEnvironmentOutcome(result).value.ready,result.ready);
  const option = contract.decodeSupportedQuantTypesOutcome(fixtures.conversion_quant_types).value.quant_types[0];
  assert.equal(typeof option.bitsPerWeight,'number');
  assert.equal(typeof option.imatrixRecommended,'boolean');
  assert.equal('backend' in option,true);
  assert.equal(Object.isFrozen(option),true);
});

test('conversion operation decoders reject malformed outcomes rather than coercing success', () => {
  for (const value of [{success:false},{success:true,extra:true}]) assert.equal(contract.decodeSuccessOutcome(value).status,'invalid');
  for (const value of [{success:true,ready:null},{success:true,ready:'false'}]) assert.equal(contract.decodeConversionEnvironmentOutcome(value).status,'invalid');
  assert.equal(contract.decodeConversionCancelledOutcome({success:true,cancelled:0}).status,'invalid');
  for (const conversion_id of ['', '   ', '\u0085', 'x'.repeat(4097), 'é'.repeat(2049)]) assert.equal(contract.decodeConversionStartedOutcome({success:true,conversion_id}).status,'invalid');
  for (const conversion_id of [' conversion ', '\uFEFF', 'é'.repeat(2048)]) assert.equal(contract.decodeConversionStartedOutcome({success:true,conversion_id}).status,'valid');
  const valid = fixtures.conversion_quant_types.quant_types[0];
  for (const patch of [{bitsPerWeight:-1},{bitsPerWeight:NaN},{bitsPerWeight:Infinity},{backend:'unknown'},{imatrixRecommended:null},{bits_per_weight:4}]) {
    assert.equal(contract.decodeSupportedQuantTypesOutcome({success:true,quant_types:[{...valid,...patch}]}).status,'invalid');
  }
  const missing = {...valid}; delete missing.backend;
  assert.equal(contract.decodeSupportedQuantTypesOutcome({success:true,quant_types:[missing]}).status,'invalid');
  assert.equal(contract.decodeBackendStatusOutcome({success:true,backends:[{backend:'unknown',name:'unknown',ready:true}]}).status,'invalid');
});

test('actual producer catalog and FTS cross the generated decoder', () => {
  const models = contract.decodeModelsOutcome(fixtures.models);
  const search = contract.decodeCatalogSearchOutcome(fixtures.search);
  assert.equal(models.status, 'valid');
  assert.equal(search.status, 'valid');
  assert.equal(Object.isFrozen(models.value.models), true);
  assert.equal(models.value.models['llm/example/partial'].artifact.downloadedBytes, 5);
  for (const model of search.value.models) assert.deepEqual(models.value.models[model.id], model);
  assert.deepEqual(search.value.models.map(model => model.id), ['llm/example/complete','llm/example/partial','llm/example/duplicate','llm/example/duplicate-peer']);
});

test('producer-impossible omitted null and missing explicit-null fields reject', () => {
  const changed = structuredClone(fixtures.models);
  changed.models['llm/example/complete'].format = null;
  assert.equal(contract.decodeModelsOutcome(changed).status, 'invalid');
  assert.equal(contract.decodePartialDownloadOutcome({success:true,action:'resume',download_id:'id',status:'queued',reason_code:null}).status, 'invalid');
});

test('map identity, duplicate consistency and partial progress cannot be weakened', () => {
  for (const mutate of [
    value => { value.models['llm/example/complete'].id = 'other'; },
    value => { value.models['llm/example/duplicate'].integrity.count = 9; },
    value => { value.models['llm/example/partial'].artifact.downloadProgressFraction = 1; },
    value => { value.models['llm/example/partial'].artifact.reasons = []; },
    value => { value.models['llm/example/partial'].artifact.downloadedBytes = -1; },
    value => { value.models['llm/example/partial'].artifact.downloadedBytes = 1.5; },
    value => { value.models['llm/example/partial'].artifact.downloadedBytes = 9007199254740992; },
    value => { value.models['llm/example/complete'].sizeBytes = 9007199254740992; },
    value => { value.models['llm/example/complete'].displayName = '   '; },
    value => { value.models['llm/example/partial'].artifact.recovery.selectedArtifactId = ' '; },
    value => { value.models['llm/example/partial'].artifact.recovery.selectedArtifactId = 'é'.repeat(2049); },
    value => { value.models['llm/example/partial'].artifact.recovery.repoId = 'owner/..'; },
    // A partial row carries exactly one of a ticket or the reason it has none.
    value => { delete value.models['llm/example/partial'].artifact.recovery; },
    value => {
      value.models['llm/example/partial'].artifact.recoveryUnavailable =
        {reasonCode:'source_not_recorded', message:'Remove it.', actions:['remove']};
    },
    value => {
      const artifact = value.models['llm/example/partial'].artifact;
      delete artifact.recovery;
      artifact.recoveryUnavailable = {reasonCode:'source_not_recorded', message:' ', actions:['remove']};
    },
    value => {
      const artifact = value.models['llm/example/partial'].artifact;
      delete artifact.recovery;
      artifact.recoveryUnavailable = {reasonCode:'unknown_reason', message:'Remove it.', actions:[]};
    },
    value => {
      const artifact = value.models['llm/example/partial'].artifact;
      delete artifact.recovery;
      artifact.recoveryUnavailable = {reasonCode:'source_not_recorded', message:'Remove it.', actions:['remove','remove']};
    },
    // Every reason offers a way forward.
    value => {
      const artifact = value.models['llm/example/partial'].artifact;
      delete artifact.recovery;
      artifact.recoveryUnavailable = {reasonCode:'source_not_recorded', message:'Remove it.', actions:[]};
    },
  ]) {
    const changed = structuredClone(fixtures.models);
    mutate(changed);
    assert.equal(contract.decodeModelsOutcome(changed).status, 'invalid');
  }
  // The reason alone, in place of the ticket, is a valid partial row.
  const explained = structuredClone(fixtures.models);
  delete explained.models['llm/example/partial'].artifact.recovery;
  explained.models['llm/example/partial'].artifact.recoveryUnavailable =
    {reasonCode:'library_not_confirmed', message:'Check that the library drive is connected, then check again.', actions:['retry']};
  assert.equal(contract.decodeModelsOutcome(explained).status, 'valid');
});

test('decoder retains no mutable alias and refuses non-JSON effects', () => {
  const changed = structuredClone(fixtures.models);
  const accepted = contract.decodeModelsOutcome(changed);
  changed.models['llm/example/complete'].displayName = 'mutated';
  assert.equal(accepted.value.models['llm/example/complete'].displayName, 'complete');
  let calls = 0;
  assert.equal(contract.decodeModelsOutcome({get success() {calls++; return true;}}).status, 'invalid');
  assert.equal(calls, 0);
});

test('actual download and recovery outcomes preserve nulls, numeric bounds and action correlations', () => {
  for (const [name, value] of [
    ['DownloadStatusOutcome',fixtures.download_status], ['DownloadListOutcome',fixtures.download_list],
    ['DownloadStartedOutcome',fixtures.download_started], ['DownloadMutationOutcome',fixtures.download_mutation],
    ['PartialDownloadOutcome',fixtures.recovery_outcome], ['RecoverDownloadParams',fixtures.recovery_request],
    ['PartialDownloadOutcome',fixtures.recovery_busy_outcome],
  ]) assert.equal(contract[`decode${name}`](value).status, 'valid', name);
  for (const [key, value] of [['progress',1.01], ['downloadedBytes',9007199254740992], ['speed',-1], ['etaSeconds',Number.POSITIVE_INFINITY]]) {
    assert.equal(contract.decodeDownloadStatusOutcome({...fixtures.download_status,[key]:value}).status, 'invalid');
  }
  assert.equal(contract.decodePartialDownloadOutcome({...fixtures.recovery_outcome,status:'paused'}).status, 'invalid');
  // A refused resume may name its reason and actions, as a catalog row does.
  const refused = {
    ...fixtures.recovery_busy_outcome, reason_code:'recovery_unavailable', error:'Remove it.',
    recovery_unavailable:{reasonCode:'files_not_published', message:'Remove it.', actions:['remove']},
  };
  assert.equal(contract.decodePartialDownloadOutcome(refused).status, 'valid');
  assert.equal(contract.decodePartialDownloadOutcome({
    ...refused, recovery_unavailable:{...refused.recovery_unavailable, actions:[]},
  }).status, 'invalid');
  // The reason belongs to a refusal answering recovery_unavailable, with its error.
  for (const mismatched of [
    {...refused, reason_code:'download_root_busy'},
    {...refused, error:'Something else.'},
    {...fixtures.recovery_outcome, recovery_unavailable:refused.recovery_unavailable},
  ]) assert.equal(contract.decodePartialDownloadOutcome(mismatched).status, 'invalid');
  const busy = contract.decodePartialDownloadOutcome(fixtures.recovery_busy_outcome);
  assert.equal(busy.value.reason_code, 'download_root_busy');
  assert.equal(busy.value.success, false);
  assert.equal(busy.value.download_id, null);
  assert.equal(contract.decodePartialDownloadOutcome({...fixtures.recovery_busy_outcome,download_id:'unexpected-admission',status:'queued'}).status, 'invalid');
  assert.equal(contract.decodeDownloadMutationOutcome({success:false}).status, 'invalid');
  // A refusal can say why with a reason code beside its sentence.
  assert.equal(contract.decodeDownloadMutationOutcome({success:false,error:'FLUX.3 is still pausing.',reason_code:'download_pausing'}).status, 'valid');
  assert.equal(contract.decodeRecoverDownloadParams({...fixtures.recovery_request,modelId:'../escape'}).status, 'invalid');
  assert.equal(contract.decodeSearchCatalogParams({query:'',offset:4294967296}).status, 'invalid');
  assert.equal(contract.decodeDownloadStatusOutcome({...fixtures.download_status,retryLimit:4294967296}).status, 'invalid');
  for (const probe of fixtures.recovery_request_probes) assert.equal(contract.decodeRecoverDownloadParams(probe.request).status === 'valid', probe.accepted);
  for (const probe of fixtures.catalog_text_probes) {
    const changed = structuredClone(fixtures.models);
    changed.models['llm/example/complete'].displayName = probe.input;
    assert.equal(contract.decodeModelsOutcome(changed).status === 'valid', probe.input === probe.emitted, JSON.stringify(probe.input));
  }
});


test('runtime cached-liveness producer booleans remain scalar and reject fabricated envelopes', () => {
  for (const [key, expected] of [['runtime_running_true', true], ['runtime_running_false', false]]) {
    assert.equal(fixtures[key], expected);
    const decoded = contract.decodeRuntimeRunningOutcome(fixtures[key]);
    assert.equal(decoded.status, 'valid');
    assert.equal(decoded.value, expected);
  }
  for (const value of [undefined, null, 0, 1, '', 'true', 'false', [], {}, { success: true }, { running: false }]) {
    assert.equal(contract.decodeRuntimeRunningOutcome(value).status, 'invalid');
  }
});

test('S3 retry availability preserves producer identity and cold refusal',()=>{
  for(const name of ['s3_retry_ready','s3_retry_cold']) assert.equal(contract.decodeS3TransferRetryState(fixtures[name]).status,'valid');
  assert.equal(contract.decodeS3TransferRetryState({...fixtures.s3_retry_ready,endpoint:'https://foreign.invalid'}).status,'invalid');
  assert.equal(contract.decodeS3TransferRetryParams({operation_id:fixtures.s3_retry_ready.operation_id,credentials:null}).status,'valid');
  assert.equal(contract.decodeS3TransferRetryParams({operation_id:fixtures.s3_retry_ready.operation_id,credentials:null,version_id:'changed'}).status,'invalid');
});


test('actual model lookup producer reports cross the versioned migration decoder', () => {
  assert.equal(fixtures.model_lookup_outcomes.length, 3);
  for (const value of fixtures.model_lookup_outcomes) {
    const decoded = contract.decodeModelLookupOutcome(value);
    assert.equal(decoded.status, 'valid');
    assert.deepEqual(JSON.parse(JSON.stringify(decoded.value)), value);
  }
  const moved = fixtures.model_lookup_outcomes.find(value => value.resolution.status === 'reclassified');
  for (const invalid of [
    {...moved, contract_version:2}, {...moved, unexpected:true},
    {...moved, resolution:{status:'reclassified'}},
    {...moved, resolution:{status:'found', replacement_model_id:'unknown/fixture/lookup'}},
    {...moved, resolution:{status:'reclassified', replacement_model_id:'../escape'}},
  ]) assert.equal(contract.decodeModelLookupOutcome(invalid).status, 'invalid');
  assert.equal(contract.decodeModelLookupParams({model_id:'llm/fixture/lookup'}).status, 'valid');
  for (const model_id of ['', ' a/b', 'a/b ', 'a/x y', 'C:/a/b', 'a/../b', 'a/./b', 'a//b', 'a/b/', 'a\\b', 'a\nb', 'x'.repeat(4097)]) {
    assert.equal(contract.decodeModelLookupParams({model_id}).status, 'invalid');
  }
});

test('Torch inspection outcomes made by Rust decode exactly and reject contradictions', () => {
  const decoders = {
    torch_runtime_options: contract.decodeTorchRuntimeOptionsOutcome,
    torch_runtime_probe: contract.decodeTorchRuntimeProbeOutcome,
    torch_alternatives: contract.decodeTorchAlternativesOutcome,
    torch_trial_failed: contract.decodeTrialTorchRuntimeOutcome,
  };
  for (const [key, decode] of Object.entries(decoders)) {
    const result = decode(fixtures[key]);
    assert.equal(result.status, 'valid', key);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
    assert.equal(decode({...fixtures[key], extra: true}).status, 'invalid', `${key} is closed`);
  }
  const options = fixtures.torch_runtime_options;
  // Every installed runtime is `qualified`; a verified record is `evidence`.
  assert.ok(options.installed.every((runtime) => runtime.qualification === 'qualified'));
  assert.equal(options.installed[0].evidence.verifiedOn, '2026-09-23');
  assert.equal('evidence' in options.installed[1], false);
  const probe = fixtures.torch_runtime_probe;
  const alternatives = fixtures.torch_alternatives;
  const trial = fixtures.torch_trial_failed;
  for (const [decode, value] of [
    [decoders.torch_runtime_options, {...options, defaultAdapter: 'cohere-asr'}],
    [decoders.torch_runtime_options, {...options, installed: [{...options.installed[0], qualification: 'maybe'}]}],
    // Evidence is a closed, complete record identity.
    [decoders.torch_runtime_options, {...options, installed: [{...options.installed[0], evidence: {...options.installed[0].evidence, scope: undefined}}]}],
    [decoders.torch_runtime_options, {...options, installed: [{...options.installed[0], evidence: {...options.installed[0].evidence, packages: []}}]}],
    [decoders.torch_runtime_probe, {...probe, adapter_status: 'passed'}],
    [decoders.torch_runtime_probe, {...probe, staleReasons: undefined}],
    [decoders.torch_runtime_probe, {...probe, capabilities: {torch_import: {status: 'passed'}}}],
    [decoders.torch_alternatives, {...alternatives, incomplete: false}],
    [decoders.torch_alternatives, {...alternatives, status: 'complete'}],
    [decoders.torch_trial_failed, {...trial, cleanup: 'unknown'}],
    [decoders.torch_trial_failed, {...trial, healthStatus: 'skipped'}],
  ]) {
    assert.equal(decode(value).status, 'invalid', JSON.stringify(value));
  }
});

test('update-stream payloads made by Rust decode exactly and stay closed', () => {
  const decoders = {
    model_library_update: contract.decodeModelLibraryUpdateNotification,
    model_library_update_resync: contract.decodeModelLibraryUpdateNotification,
    runtime_profile_update: contract.decodeRuntimeProfileUpdateFeed,
    serving_status_update: contract.decodeServingStatusUpdateFeed,
    status_telemetry_update: contract.decodeStatusTelemetryUpdateNotification,
    download_push: contract.decodeModelDownloadUpdateOutcome,
  };
  for (const [key, decode] of Object.entries(decoders)) {
    const result = decode(fixtures[key]);
    assert.equal(result.status, 'valid', `${key}: ${result.message}`);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), fixtures[key]);
    const invalid = decode({...fixtures[key], extra: true});
    assert.equal(invalid.status, 'invalid', `${key} is closed`);
    assert.match(invalid.message, /unexpected field "extra"/);
  }
  const telemetry = fixtures.status_telemetry_update;
  for (const value of [
    {...telemetry, snapshot: {...telemetry.snapshot, revision: -1}},
    {...telemetry, snapshot: {...telemetry.snapshot, status: {...telemetry.snapshot.status, notices: [42]}}},
    {...fixtures.runtime_profile_update, events: [{...fixtures.runtime_profile_update.events[0], provider: 'unknown'}]},
  ]) {
    const decode = value.snapshot ? decoders.status_telemetry_update : decoders.runtime_profile_update;
    assert.equal(decode(value).status, 'invalid', JSON.stringify(value).slice(0, 120));
  }
  // Pull snapshots decode with the declarations their push notification uses.
  for (const [value, decode] of [
    [telemetry.snapshot, contract.decodeStatusTelemetrySnapshot],
    [telemetry.snapshot.network, contract.decodeNetworkStatusResponse],
    [telemetry.snapshot.library, contract.decodeLibraryStatusResponse],
    [fixtures.runtime_profiles_snapshot, contract.decodeRuntimeProfilesSnapshotResponse],
    [fixtures.serving_status, contract.decodeServingStatusResponse],
    [fixtures.hf_model_search, contract.decodeHfModelSearchOutcome],
    [fixtures.hf_model_search_failed, contract.decodeHfModelSearchOutcome],
  ]) {
    const result = decode(value);
    assert.equal(result.status, 'valid', result.message);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), value);
    assert.equal(decode({...value, extra: true}).status, 'invalid');
  }
  // Nested records are closed too; the free-form model card stays open.
  const [model] = fixtures.hf_model_search.models;
  assert.equal(contract.decodeHfModelSearchOutcome({...fixtures.hf_model_search,
    models: [{...model, extra: true}]}).status, 'invalid');
  assert.equal(contract.decodeHfModelSearchOutcome({...fixtures.hf_model_search,
    models: [{...model, modelCard: {...model.modelCard, anything: [1, 'two']}}]}).status, 'valid');
  // The engine answer: chat engines run a text GGUF, the 3D engine refuses its task.
  assert.deepEqual(model.runtimeProviders.filter((entry) => entry.runnable).map((entry) => entry.provider),
    ['llama_cpp']);
  const trellis = model.runtimeProviders.find((entry) => entry.provider === 'trellis_cpp');
  assert.equal(trellis.refusal.code, 'unsupported_task');
  assert.equal(model.servingTask.state, 'known');
  assert.deepEqual(model.downloadOptions[0].libraryModelIds, ['llm/example/model-q4_k_m']);
  for (const patch of [{runnable: 'yes'}, {provider: 'warp'}, {extra: true}]) {
    const runtimeProviders = [{...model.runtimeProviders[0], ...patch}];
    assert.equal(contract.decodeHfModelSearchOutcome({...fixtures.hf_model_search,
      models: [{...model, runtimeProviders}]}).status, 'invalid');
  }
  const snapshot = fixtures.runtime_profiles_snapshot.snapshot;
  assert.equal(contract.decodeRuntimeProfilesSnapshotResponse({...fixtures.runtime_profiles_snapshot,
    snapshot: {...snapshot, profiles: [{...snapshot.profiles[0], provider: 'unknown'}]}}).status, 'invalid');
  const serving = fixtures.serving_status.snapshot;
  assert.equal(contract.decodeServingStatusResponse({...fixtures.serving_status,
    snapshot: {...serving, served_models: [{...serving.served_models[0], extra: 1}]}}).status, 'invalid');
});

// SF-01 family B1: model import, Hugging Face auth and search requests,
// download start and conversion requests.
test('model-import and Hugging Face auth replies decode every producer variant', () => {
  for (const [key, decode] of [
    ['import_batch', contract.decodeImportBatchOutcome],
    ['import_batch_empty', contract.decodeImportBatchOutcome],
    ['import_external_diffusers', contract.decodeModelImportResult],
    ['import_path_classifications', contract.decodeImportPathClassificationsOutcome],
    ['model_import_plans', contract.decodeModelImportPlansOutcome],
    ['source_import_started', contract.decodeSourceImportStartedOutcome],
    ['reidentification', contract.decodeReidentificationOutcome],
    ['source_lookup_status', contract.decodeSourceLookupStatusOutcome],
    ['source_lookup_status_idle', contract.decodeSourceLookupStatusOutcome],
    ['hf_metadata_lookup_found', contract.decodeHfMetadataLookupOutcome],
    ['hf_metadata_lookup_not_found', contract.decodeHfMetadataLookupOutcome],
    ['hf_metadata_lookup_failed', contract.decodeHfMetadataLookupOutcome],
    ['sharded_sets', contract.decodeShardedSetsOutcome],
    ['file_type_valid', contract.decodeFileTypeValidationResponse],
    ['file_type_error', contract.decodeFileTypeValidationResponse],
    ['embedded_metadata_gguf', contract.decodeEmbeddedMetadataOutcome],
    ['embedded_metadata_safetensors', contract.decodeEmbeddedMetadataOutcome],
    ['embedded_metadata_failed', contract.decodeEmbeddedMetadataOutcome],
    ['embedded_metadata_unsupported', contract.decodeEmbeddedMetadataOutcome],
    ['hf_auth_authenticated', contract.decodeHfAuthOutcome],
    ['hf_auth_anonymous', contract.decodeHfAuthOutcome],
    ['hf_token_mutation', contract.decodeSuccessOutcome],
    ['github_token_status', contract.decodeGitHubTokenOutcome],
    ['github_token_anonymous', contract.decodeGitHubTokenOutcome],
  ]) {
    const value = fixtures[key];
    assert.ok(value !== undefined, key);
    const result = decode(value);
    assert.equal(result.status, 'valid', `${key}: ${result.message}`);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), value);
    if (!Array.isArray(value)) assert.equal(decode({...value, extra: true}).status, 'invalid', key);
  }
  // The real classifier and shard detector ran on temporary files.
  assert.ok(fixtures.import_path_classifications.length >= 4);
  assert.ok(Object.values(fixtures.sharded_sets.sets).some((files) => files.length === 2));
  assert.equal(contract.decodeImportPathClassificationsOutcome([]).status, 'invalid');
  // Variants keep their discriminants: a lookup cannot be found without metadata.
  const found = fixtures.hf_metadata_lookup_found;
  const failed = fixtures.hf_metadata_lookup_failed;
  for (const value of [{...found, metadata: null}, {...found, found: false}, {...failed, success: true},
    {...fixtures.hf_metadata_lookup_not_found, metadata: found.metadata}]) {
    assert.equal(contract.decodeHfMetadataLookupOutcome(value).status, 'invalid', JSON.stringify(value).slice(0, 120));
  }
  const read = fixtures.embedded_metadata_safetensors;
  for (const value of [{...read, metadata: {n: Number.MAX_SAFE_INTEGER + 2}}, {...read, file_type: 'bin'},
    {...fixtures.embedded_metadata_failed, metadata: {}}, {...read, success: false}]) {
    assert.equal(contract.decodeEmbeddedMetadataOutcome(value).status, 'invalid', JSON.stringify(value).slice(0, 120));
  }
  // The auth status names the account, never the token.
  for (const key of ['hf_auth_authenticated', 'hf_auth_anonymous']) {
    assert.deepEqual(Object.keys(fixtures[key]).sort(),
      ['authenticated', 'legacy_token_file', 'pumas_token_saved', 'success', 'token_source', 'token_store', 'username']);
  }
  assert.equal(contract.decodeHfAuthOutcome({...fixtures.hf_auth_authenticated, token: 'hf_x'}).status, 'invalid');
  // The GitHub token status says where the token comes from, never the token.
  for (const key of ['github_token_status', 'github_token_anonymous']) {
    assert.deepEqual(Object.keys(fixtures[key]).sort(), ['saved_token', 'success', 'token_source', 'token_store']);
  }
  assert.equal(contract.decodeGitHubTokenOutcome({...fixtures.github_token_status, token: 'ghp_x'}).status, 'invalid');
  // A store that is unavailable always says why.
  assert.equal(contract.decodeGitHubTokenOutcome({...fixtures.github_token_anonymous,
    token_store: {status: 'unavailable'}}).status, 'invalid');
});

test('model-import, search, download-start and conversion requests match the Rust request types', () => {
  const decoders = {
    import_external_diffusers_directory: contract.decodeExternalDiffusersImportParams,
    classify_model_import_paths: contract.decodeClassifyModelImportPathsParams,
    plan_model_import: contract.decodePlanModelImportParams,
    start_source_import: contract.decodeStartSourceImportParams,
    reidentify_imported_models: contract.decodeReidentifyImportedModelsParams,
    lookup_hf_metadata_for_file: contract.decodeModelFileParams,
    validate_file_type: contract.decodeModelFileParams,
    lookup_hf_metadata_for_bundle_directory: contract.decodeBundleDirectoryParams,
    detect_sharded_sets: contract.decodeDetectShardedSetsParams,
    search_hf_models: contract.decodeSearchHfModelsParams,
    set_card_media_settings: contract.decodeSetCardMediaSettingsParams,
    set_hf_cache_settings: contract.decodeSetHfCacheSettingsParams,
    start_model_download_from_hf: contract.decodeDownloadModelFromHfParams,
    start_model_conversion: contract.decodeStartModelConversionParams,
    cancel_model_conversion: contract.decodeConversionIdParams,
  };
  const probes = fixtures.model_import_request_probes;
  assert.ok(probes.some((probe) => probe.accepted) && probes.some((probe) => !probe.accepted));
  for (const probe of probes) {
    const result = decoders[probe.method](probe.params);
    assert.equal(result.status, probe.accepted ? 'valid' : 'invalid', JSON.stringify(probe));
    if (probe.accepted) assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
  }
  assert.equal(contract.decodePlanModelImportParams({items: []}).status, 'invalid');
  assert.equal(contract.decodeClassifyModelImportPathsParams({paths: []}).status, 'invalid');
  assert.equal(contract.decodeModelFileParams({file_path: '/m/a.gguf', filename: 'a.gguf'}).status, 'invalid');
});

test('model-library and link replies decode the actual producer values (SF-01 family B2)', () => {
  const cases = {
    related_models: contract.decodeRelatedModelsOutcome,
    related_models_empty: contract.decodeRelatedModelsOutcome,
    resolved_model_package_facts: contract.decodeResolvedModelPackageFacts,
    model_package_facts_summary: contract.decodeModelPackageFactsSummaryResult,
    model_package_facts_summary_missing: contract.decodeModelPackageFactsSummaryResult,
    model_package_facts_summary_snapshot: contract.decodeModelPackageFactsSummarySnapshot,
    model_library_updates_feed: contract.decodeModelLibraryUpdateNotification,
    model_library_updates_feed_stale: contract.decodeModelLibraryUpdateNotification,
    pumas_model_ref: contract.decodePumasModelRef,
    pumas_model_ref_minimal: contract.decodePumasModelRef,
    refetch_model_metadata: contract.decodeRefetchModelMetadataOutcome,
    model_documents: contract.decodeModelDocumentsResponse,
    model_documents_empty: contract.decodeModelDocumentsResponse,
    model_prepared_files: contract.decodeModelPreparedFilesResponse,
    model_prepared_files_empty: contract.decodeModelPreparedFilesResponse,
    prepared_files_removed: contract.decodeRemovePreparedFilesResponse,
    prepared_files_refused: contract.decodeRemovePreparedFilesResponse,
    companion_backfill: contract.decodeCompanionBackfillReport,
    companion_backfill_dry_run_empty: contract.decodeCompanionBackfillReport,
    scan_shared_storage: contract.decodeSharedStorageScanOutcome,
    migration_dry_run: contract.decodeMigrationDryRunOutcome,
    migration_execution: contract.decodeMigrationExecutionOutcome,
    migration_reports: contract.decodeMigrationReportsOutcome,
    migration_reports_empty: contract.decodeMigrationReportsOutcome,
    migration_report_deleted: contract.decodeMigrationReportDeletedOutcome,
    migration_report_not_deleted: contract.decodeMigrationReportDeletedOutcome,
    migration_reports_pruned: contract.decodeMigrationReportsPrunedOutcome,
    delete_model_with_cascade: contract.decodeDeleteModelResponse,
    clean_broken_links: contract.decodeCleanBrokenLinksResponse,
    remove_orphaned_links: contract.decodeRemoveOrphanedLinksOutcome,
    file_link_count: contract.decodeFileLinkCountOutcome,
    files_writable: contract.decodeFilesWritableOutcome,
    set_model_link_exclusion: contract.decodeBaseResponse,
    set_model_link_exclusion_refused: contract.decodeBaseResponse,
    link_exclusions: contract.decodeLinkExclusionsResponse,
  };
  for (const [key, decode] of Object.entries(cases)) {
    const value = fixtures[key];
    assert.ok(value !== undefined, `producer fixture ${key}`);
    const result = decode(value);
    assert.equal(result.status, 'valid', `${key}: ${result.message}`);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), value, key);
    assert.equal(decode({...value, extra: true}).status, 'invalid', `${key} is closed`);
  }
  // The real link-count and writability handlers produced these values.
  assert.equal(fixtures.file_link_count.count, 2);
  assert.deepEqual(fixtures.files_writable.results.map((entry) => entry.writable), [true, true, false]);
  // Variants keep their meaning: a refusal carries its reason, success none.
  assert.equal(fixtures.set_model_link_exclusion_refused.success, false);
  for (const value of [{success: true, error: 'contradiction'}, {success: false}]) {
    assert.equal(contract.decodeBaseResponse(value).status, 'invalid', JSON.stringify(value));
  }
  // Nested records are closed; free-form JSON stays free-form.
  const facts = fixtures.resolved_model_package_facts;
  assert.equal(contract.decodeResolvedModelPackageFacts({...facts,
    artifact: {...facts.artifact, extra: true}}).status, 'invalid');
  assert.equal(contract.decodeResolvedModelPackageFacts({...facts,
    artifact: {...facts.artifact, artifact_kind: 'tarball'}}).status, 'invalid');
  assert.equal(contract.decodeResolvedModelPackageFacts({...facts,
    generation_defaults: {...facts.generation_defaults, defaults: {any: [1, {deep: null}]}}}).status, 'valid');
  const refetched = fixtures.refetch_model_metadata;
  assert.equal(contract.decodeRefetchModelMetadataOutcome({...refetched, metadata: [1]}).status, 'invalid');
  assert.equal(contract.decodeRefetchModelMetadataOutcome({...refetched, success: false}).status, 'invalid');
  assert.equal(contract.decodeModelLibraryUpdateNotification({...fixtures.model_library_updates_feed,
    events: [{...fixtures.model_library_updates_feed.events[0], change_kind: 'renamed'}]}).status, 'invalid');
  assert.equal(contract.decodeSharedStorageScanOutcome({success: true,
    result: {...fixtures.scan_shared_storage.result, modelsFound: -1}}).status, 'invalid');
});

test('model-library and link requests never admit what the backend refuses (SF-01 family B2)', () => {
  const decoders = {
    set_model_category: contract.decodeSetModelCategoryParams,
    get_link_health: contract.decodeGetLinkHealthParams,
    remove_orphaned_links: contract.decodeVersionTagParams,
    get_file_link_count: contract.decodeFilePathParams,
    check_files_writable: contract.decodeFilePathsParams,
    set_model_link_exclusion: contract.decodeSetModelLinkExclusionParams,
    get_link_exclusions: contract.decodeAppIdParams,
    get_related_models: contract.decodeGetRelatedModelsParams,
    model_package_facts_summary_snapshot: contract.decodeModelPackageFactsSummarySnapshotParams,
    list_model_library_updates_since: contract.decodeModelLibraryUpdatesSinceParams,
    resolve_pumas_model_ref: contract.decodeResolvePumasModelRefParams,
    backfill_model_companion_files: contract.decodeBackfillModelCompanionFilesParams,
    backfill_library_companion_files: contract.decodeBackfillLibraryCompanionFilesParams,
    delete_model_migration_report: contract.decodeDeleteModelMigrationReportParams,
    prune_model_migration_reports: contract.decodePruneModelMigrationReportsParams,
    register_library_volume: contract.decodeRegisterLibraryVolumeParams,
    check_library_volume: contract.decodeCheckLibraryVolumeParams,
    unregister_library_volume: contract.decodeLibraryVolumeIdParams,
    move_model_to_volume: contract.decodeMoveModelToVolumeParams,
    cancel_model_move: contract.decodeCancelModelMoveParams,
    check_unfinished_change: contract.decodeCheckUnfinishedChangeParams,
    forget_library_volume: contract.decodeForgetLibraryVolumeParams,
    choose_library_volume_records: contract.decodeChooseLibraryVolumeRecordsParams,
    open_found_library_volume: contract.decodeOpenFoundLibraryVolumeParams,
    dismiss_found_library_volume: contract.decodeDismissFoundLibraryVolumeParams,
  };
  const probes = fixtures.model_library_request_probes;
  assert.ok(Array.isArray(probes) && probes.length > 0);
  const admittedByDesktop = new Set();
  for (const probe of probes) {
    const decode = decoders[probe.method];
    assert.ok(decode, `decoder for ${probe.method}`);
    const result = decode(probe.params);
    // A declaration may be stricter than the backend (canonical spelling
    // only), never looser; for these canonical probes the two agree exactly.
    assert.equal(result.status === 'valid', probe.accepted, JSON.stringify(probe).slice(0, 160));
    if (result.status === 'valid') {
      assert.deepEqual(JSON.parse(JSON.stringify(result.value)), probe.params);
      assert.equal(decode({...probe.params, extra: true}).status, 'invalid', `${probe.method} is closed`);
      admittedByDesktop.add(probe.method);
    }
  }
  assert.deepEqual([...admittedByDesktop].sort(), Object.keys(decoders).sort(),
    'every method has an admitted canonical request');
});

test('runtime, serving, model-operation, artifact, local Ollama, plugin and version replies made by Rust decode exactly and stay closed', () => {
  const replies = [
    ['disk_space', contract.decodeDiskSpaceResponse],
    ['launcher_version', contract.decodeLauncherVersionOutcome],
    ['launcher_update_check', contract.decodeUpdateCheckResult],
    ['plugins', contract.decodePluginsOutcome],
    ['plugins_every_field', contract.decodePluginsOutcome],
    ['connectors', contract.decodeConnectorsOutcome],
    ['remote.providers', contract.decodeRemoteProvidersOutcome],
    ['remote.provider', contract.decodeRemoteProviderOutcome],
    ['remote.provider_refused', contract.decodeRemoteProviderOutcome],
    ['remote.catalog', contract.decodeRemoteCatalogOutcome],
    ['remote.catalog_refused', contract.decodeRemoteCatalogOutcome],
    ['usage.report', contract.decodeUsageReportOutcome],
    ['usage.report_refused', contract.decodeUsageReportOutcome],
    ['usage.settings', contract.decodeUsageSettingsOutcome],
    ['usage.cleared', contract.decodeClearUsageOutcome],
    ['usage.budgets', contract.decodeBudgetsOutcome],
    ['usage.budget_refused', contract.decodeBudgetsOutcome],
    ['access.policy', contract.decodeAccessPolicyOutcome],
    ['access.grant_refused', contract.decodeAccessGrantOutcome],
    ['access.allowed', contract.decodeCheckAccessOutcome],
    ['access.denied', contract.decodeCheckAccessOutcome],
    ['access.settings', contract.decodeAccessSettingsOutcome],
    ['access.key_issued', contract.decodeEndpointKeyOutcome],
    ['network_endpoint.on', contract.decodeNetworkEndpointOutcome],
    ['network_endpoint.refused', contract.decodeNetworkEndpointOutcome],
    ['request_scheduler.busy', contract.decodeRequestSchedulerOutcome],
    ['request_scheduler.refused', contract.decodeRequestSchedulerOutcome],
    ['operation_status_success', contract.decodeOperationStatusOutcome],
    ['operation_status_failed', contract.decodeOperationStatusOutcome],
    ['operation_status_failed_because', contract.decodeOperationStatusOutcome],
    ['runtime_profile_mutation', contract.decodeRuntimeProfileMutationResponse],
    ['runtime_profile_mutation_failed', contract.decodeRuntimeProfileMutationResponse],
    ['runtime_profile_launch', contract.decodeLaunchResponse],
    ['runtime_profile_launch_refused', contract.decodeLaunchResponse],
    ['runtime_profile_stopped', contract.decodeRuntimeProfileStopOutcome],
    ['runtime_profile_not_stopped', contract.decodeRuntimeProfileStopOutcome],
    ['serving_validation', contract.decodeModelServeValidationResponse],
    ['serving_validation_valid', contract.decodeModelServeValidationResponse],
    ['serve_model', contract.decodeServeModelResponse],
    ['serve_model_failed', contract.decodeServeModelResponse],
    ['unserve_model', contract.decodeUnserveModelResponse],
    ...fixtures.model_operation_replies.map((_, index) => [`model_operation_replies.${index}`, contract.decodeModelOperationReply]),
    ...fixtures.model_capabilities_replies.map((_, index) => [`model_capabilities_replies.${index}`, contract.decodeModelCapabilitiesReply]),
    ['generated_artifacts', contract.decodeGeneratedArtifactsReply],
    ['generated_artifacts_refused', contract.decodeGeneratedArtifactsReply],
    ['generated_artifact_deleted', contract.decodeDeleteGeneratedArtifactReply],
    ['generated_artifact_not_deleted', contract.decodeDeleteGeneratedArtifactReply],
    ['local_ollama.removal', contract.decodeLocalOllamaRemovalOutcome],
    ['local_ollama.versions_removed', contract.decodeLocalOllamaVersionsRemovedOutcome],
    ['release_size', contract.decodeReleaseSize],
    ['release_size_archive_only', contract.decodeReleaseSize],
  ];
  const fixture = (key) => key.split('.').reduce((value, part) => value[part], fixtures);
  // The text, embeddings, image, decisions, relevance, video, mesh and audio
  // results, then an admitted and a refused failure.
  assert.equal(fixtures.model_operation_replies.length, 10);
  assert.ok(fixtures.plugins.plugins.length >= 5, 'the shipped plugin manifests load');
  for (const [key, decode] of replies) {
    const value = fixture(key);
    const result = decode(value);
    assert.equal(result.status, 'valid', `${key}: ${result.message}`);
    assert.deepEqual(JSON.parse(JSON.stringify(result.value)), value, key);
    assert.equal(decode({...value, extra: true}).status, 'invalid', `${key} is closed`);
  }
  // Envelopes whose producer always succeeds, and a refusal without its reason.
  for (const [value, decode] of [
    [{...fixtures.local_ollama.removal, success: false}, contract.decodeLocalOllamaRemovalOutcome],
    [{...fixtures.plugins, success: false}, contract.decodePluginsOutcome],
    [{success: false}, contract.decodeOperationStatusOutcome],
    [{success: true, error: 'contradiction'}, contract.decodeOperationStatusOutcome],
    [{deleted: false}, contract.decodeDeleteGeneratedArtifactReply],
    [{error: {code: 'unknown', message: 'x'}}, contract.decodeGeneratedArtifactsReply],
    [{...fixtures.release_size, total_size: -1}, contract.decodeReleaseSize],
    [{...fixtures.disk_space, total: Number.MAX_SAFE_INTEGER + 2}, contract.decodeDiskSpaceResponse],
  ]) {
    assert.equal(decode(value).status, 'invalid', JSON.stringify(value).slice(0, 120));
  }
  // Nested records are closed; free-form plugin and artifact JSON stays open.
  const [plugin] = fixtures.plugins_every_field.plugins;
  assert.equal(contract.decodePluginsOutcome({...fixtures.plugins_every_field,
    plugins: [{...plugin, extra: true}]}).status, 'invalid');
  const listing = fixtures.generated_artifacts;
  assert.equal(contract.decodeGeneratedArtifactsReply({...listing,
    artifacts: [{...listing.artifacts[0], facts: {anything: [1, 'two', {three: null}]}}]}).status, 'valid');
  assert.equal(contract.decodeGeneratedArtifactsReply({...listing,
    artifacts: [{...listing.artifacts[0], extra: 1}]}).status, 'invalid');
});

test('runtime-profile and serving requests serialized from the Rust types decode', () => {
  for (const [key, decode] of [
    ['upsert_runtime_profile_request', contract.decodeUpsertRuntimeProfileParams],
    ['set_model_runtime_route_request', contract.decodeSetModelRuntimeRouteParams],
    ['serve_model_request', contract.decodeServeModelParams],
    ['serve_model_request', contract.decodeValidateModelServingConfigParams],
  ]) {
    const result = decode(fixtures[key]);
    assert.equal(result.status, 'valid', `${key}: ${result.message}`);
    assert.equal(decode({...fixtures[key], extra: true}).status, 'invalid', `${key} is closed`);
  }
  // Rust reads omitted defaulted fields; the declaration does too.
  const {enabled, device, scheduler, ...minimal} = fixtures.upsert_runtime_profile_request.profile;
  assert.ok(enabled !== undefined && device !== undefined && scheduler !== undefined);
  assert.equal(contract.decodeUpsertRuntimeProfileParams({profile: minimal}).status, 'valid');
  assert.equal(contract.decodeUpsertRuntimeProfileParams({profile: {...minimal, provider: 'unknown'}}).status, 'invalid');
});
