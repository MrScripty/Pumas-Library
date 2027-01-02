// SF-01: every RPC method the desktop bridge calls decodes its request and its
// reply with an exported declaration. These tests cross the compiled, bundled
// preload (the renderer's real boundary) with a stubbed `ipcRenderer`.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import { RPC_METHOD_CONTRACTS, RPC_METHOD_NAMES } from '../dist/rpc-method-registry.js';
import { validateApiCallPayload } from '../dist/ipc-validation.js';

const PRELOAD = readFileSync(new URL('../dist/preload.js', import.meta.url), 'utf8');

function loadPreload() {
  let api;
  let reply;
  const invocations = [];
  const electron = {
    contextBridge: { exposeInMainWorld: (_name, value) => { api = value; } },
    ipcRenderer: {
      invoke: async (...args) => { invocations.push(args); return reply; },
      sendSync: () => undefined,
      on: () => {},
      removeListener: () => {},
    },
    webUtils: { getPathForFile: () => '' },
  };
  const module = { exports: {} };
  runInNewContext(PRELOAD, { exports: module.exports, module, require: () => electron }, { filename: 'dist/preload.js' });
  return { api, invocations, respondWith: (value) => { reply = value; } };
}

const ID = 'c3f7d104-1234-4321-abcd-aaaaaaaaaaaa';
const MODEL = 'llm/example/model';
const S3_SOURCE = { operation_id: ID, endpoint: 'https://source.invalid', region: 'fixture-region',
  bucket: 'fixture-bucket', addressing: 'path' };
const S3_OBJECT = { ...S3_SOURCE, key: 'models/weights.gguf', version_id: 'v1', filename: 'weights.gguf',
  sha256: 'a'.repeat(64), family: 'fixture', official_name: 'Fixture' };
const S3_BUNDLE = { ...S3_SOURCE, family: 'fixture', official_name: 'Fixture', primary_logical_path: 'weights.gguf',
  files: [{ key: 'models/weights.gguf', version_id: 'v1', logical_path: 'weights.gguf', sha256: 'a'.repeat(64) },
    { key: 'models/config.json', version_id: 'v2', logical_path: 'config.json', sha256: 'b'.repeat(64) }] };
const S3_CREDENTIALS = { access_key_id: 'SYNTHETICKEY', secret_access_key: 'synthetic-secret', session_token: null };
const SERVING = { provider: 'llama_cpp', profile_id: 'llama-cpp-default', device_mode: 'auto' };
const S3_CONFIG = { name: 'Fixture models', uri: 's3://fixture-bucket/models', region: 'us-east-1', credentials: { mode: 'keychain' } };

/**
 * One valid bridge call per RPC method. A method without an entry fails the
 * completeness test, so a new bridge method cannot skip this coverage.
 */
const BRIDGE_CALLS = {
  get_status_telemetry_snapshot: (api) => api.get_status_telemetry_snapshot(),
  get_disk_space: (api) => api.get_disk_space(),
  get_launcher_version: (api) => api.get_launcher_version(),
  check_launcher_updates: (api) => api.check_launcher_updates(false),
  get_plugins: (api) => api.get_plugins(),
  get_connectors: (api) => api.get_connectors(),
  get_connector_status: (api) => api.get_connector_status('community-tokens'),
  install_connector: (api) => api.install_connector('community-tokens', undefined, 'upstream-download'),
  restore_connector_install: (api) => api.restore_connector_install('community-tokens'),
  list_connector_versions: (api) => api.list_connector_versions('community-tokens', true),
  list_connector_cloud_models: (api) => api.list_connector_cloud_models('community-tokens'),
  read_connector_enrollment_code: (api) => api.read_connector_enrollment_code('community-tokens', 'CODE', 'http://127.0.0.1:8080'),
  start_connector_enrollment: (api) => api.start_connector_enrollment('community-tokens', 'INVITE'),
  cancel_connector_enrollment: (api) => api.cancel_connector_enrollment('community-tokens'),
  accept_connector_notice: (api) => api.accept_connector_notice('community-tokens', '1-abc'),
  set_connector_sharing: (api) => api.set_connector_sharing('community-tokens', true),
  set_connector_policy: (api) => api.set_connector_policy({ connector_id: 'community-tokens', allowed_endpoints: ['chat'] }),
  remove_connector_enrollment: (api) => api.remove_connector_enrollment('community-tokens'),
  get_remote_providers: (api) => api.get_remote_providers(),
  set_remote_provider: (api) => api.set_remote_provider({ provider_id: 'openrouter', enabled: true, base_url: null }),
  get_remote_catalog: (api) => api.get_remote_catalog('openrouter'),
  refresh_remote_catalog: (api) => api.refresh_remote_catalog('openrouter'),
  get_usage_report: (api) => api.get_usage_report({ from: '2026-12-01T00:00:00Z', group_by: ['principal', 'model'], filter: { outcome: 'completed' } }),
  set_usage_settings: (api) => api.set_usage_settings({ retention_days: 90 }),
  clear_usage_records: (api) => api.clear_usage_records(),
  get_budgets: (api) => api.get_budgets(),
  set_budget: (api) => api.set_budget({ provider: 'openrouter', principal: 'owner', period: { kind: 'month' }, limit: { unit: 'usd', amount: '5' } }),
  remove_budget: (api) => api.remove_budget('a1'),
  get_access_policy: (api) => api.get_access_policy(),
  set_access_grant: (api) => api.set_access_grant({ principal: 'endpoint_key:0123456789abcdef', selector: { kind: 'all_local' }, operations: ['chat'] }),
  remove_access_grant: (api) => api.remove_access_grant('grant-0123456789abcdef'),
  check_access: (api) => api.check_access({ principal: 'owner', model_id: MODEL }),
  set_access_settings: (api) => api.set_access_settings({ require_endpoint_key: true }),
  get_network_endpoint: (api) => api.get_network_endpoint(),
  set_network_endpoint: (api) => api.set_network_endpoint({ enabled: true, settings: { interface: 'eth0', address: '192.168.1.2', port: 9400, encryption: 'tls', host_names: ['desk.local'] } }),
  create_network_certificate: (api) => api.create_network_certificate(),
  use_network_certificate: (api) => api.use_network_certificate({ certificate_pem: 'synthetic', private_key_pem: 'synthetic' }),
  get_request_scheduler: (api) => api.get_request_scheduler(),
  set_request_scheduler: (api) => api.set_request_scheduler({ enabled: true, settings: { max_wait_seconds: 600, places: 47, keep_free_gpu_bytes: 0, keep_free_system_bytes: 0, unload_all: true, unload_idle_seconds: 1800, longest_lease_seconds: 900, may_go_ahead: 8, provider_limits: { openai: 4 } } }),
  set_key_may_be_interactive: (api) => api.set_key_may_be_interactive('0123456789abcdef', true),
  set_key_may_load: (api) => api.set_key_may_load('0123456789abcdef', true),
  cancel_waiting_request: (api) => api.cancel_waiting_request(7),
  set_model_pinned: (api) => api.set_model_pinned(MODEL, true),
  end_model_lease: (api) => api.end_model_lease(9),
  forget_model_run: (api) => api.forget_model_run(MODEL, 'llama-cpp-default'),
  create_endpoint_key: (api) => api.create_endpoint_key('Laptop', 'Sam'),
  rotate_endpoint_key: (api) => api.rotate_endpoint_key('0123456789abcdef'),
  revoke_endpoint_key: (api) => api.revoke_endpoint_key('0123456789abcdef'),
  open_path: (api) => api.open_path('/tmp/models'),
  open_active_install: (api) => api.open_active_install('llama-cpp'),
  get_runtime_providers: (api) => api.get_runtime_providers(),
  get_model_parts: (api) => api.get_model_parts(MODEL),
  set_model_components: (api) => api.set_model_components(MODEL, { runtime: 'strata', slots: [{ slot: 'shard1', file: 'a.gguf' }] }),
  clear_model_components: (api) => api.clear_model_components(MODEL),
  get_model_run_options: (api) => api.get_model_run_options(MODEL),
  get_runtime_profiles_snapshot: (api) => api.get_runtime_profiles_snapshot(),
  upsert_runtime_profile: (api) => api.upsert_runtime_profile({ profile_id: 'llama-cpp-default', provider: 'llama_cpp',
    provider_mode: 'llama_cpp_router', management_mode: 'managed', name: 'llama.cpp' }),
  delete_runtime_profile: (api) => api.delete_runtime_profile('llama-cpp-default'),
  set_model_runtime_route: (api) => api.set_model_runtime_route({ provider: 'llama_cpp', model_id: MODEL }),
  clear_model_runtime_route: (api) => api.clear_model_runtime_route('llama_cpp', MODEL),
  launch_runtime_profile: (api) => api.launch_runtime_profile('llama-cpp-default'),
  stop_runtime_profile: (api) => api.stop_runtime_profile('llama-cpp-default'),
  stop_runtime_profile_if_generation: (api) => api.stop_runtime_profile_if_generation('llama-cpp-default', '1'),
  get_serving_status: (api) => api.get_serving_status(),
  validate_model_serving_config: (api) => api.validate_model_serving_config({ model_id: MODEL, config: SERVING }),
  serve_model: (api) => api.serve_model({ model_id: MODEL, config: SERVING }),
  unserve_model: (api) => api.unserve_model({ model_id: MODEL }),
  run_model_operation: (api) => api.run_model_operation({ contract_version: 1, request_id: 'request-1', model: 'example',
    input: { kind: 'text', text: 'Hello' }, output: 'text' }),
  get_model_capabilities: (api) => api.get_model_capabilities(MODEL, null),
  list_generated_artifacts: (api) => api.list_generated_artifacts(),
  delete_generated_artifact: (api) => api.delete_generated_artifact('artifact-1'),
  launch_torch: (api) => api.launch_torch(),
  stop_torch: (api) => api.stop_torch(),
  get_local_ollama_removal: (api) => api.get_local_ollama_removal(),
  accept_local_ollama_proposal: (api) => api.accept_local_ollama_proposal(MODEL),
  acknowledge_local_ollama_removal: (api) => api.acknowledge_local_ollama_removal(),
  remove_local_ollama_versions: (api) => api.remove_local_ollama_versions(),
  get_available_versions: (api) => api.get_available_versions(false, 'llama-cpp'),
  get_installed_versions: (api) => api.get_installed_versions('llama-cpp'),
  get_active_version: (api) => api.get_active_version('llama-cpp'),
  get_default_version: (api) => api.get_default_version('llama-cpp'),
  set_default_version: (api) => api.set_default_version('v1.0.0', 'llama-cpp'),
  switch_version: (api) => api.switch_version('v1.0.0', 'llama-cpp'),
  install_version: (api) => api.install_version('v1.0.0', 'llama-cpp'),
  remove_version: (api) => api.remove_version('v1.0.0', 'llama-cpp'),
  get_version_repair: (api) => api.get_version_repair('b1', 'llama-cpp'),
  repair_version: (api) => api.repair_version('b1', 'llama-cpp'),
  cancel_installation: (api) => api.cancel_installation('llama-cpp'),
  get_installation_progress: (api) => api.get_installation_progress('llama-cpp'),
  list_runtime_installs: (api) => api.list_runtime_installs(),
  dismiss_runtime_install_failure: (api) =>
    api.dismiss_runtime_install_failure('llama-cpp', '2026-12-22T10:00:00+00:00'),
  get_version_status: (api) => api.get_version_status('llama-cpp'),
  get_version_info: (api) => api.get_version_info('v1.0.0', 'llama-cpp'),
  get_github_cache_status: (api) => api.get_github_cache_status('llama-cpp'),
  calculate_release_size: (api) => api.calculate_release_size('v1.0.0'),
  get_torch_runtime_options: (api) => api.get_torch_runtime_options(),
  preview_torch_runtime: (api) => api.preview_torch_runtime({ tag: 'v2.7.0', build: 'cu128', python: '3.12' }),
  get_torch_runtime_probe: (api) => api.get_torch_runtime_probe('v2.7.0'),
  trial_torch_runtime: (api) => api.trial_torch_runtime('v2.7.0', 'torch-default'),
  get_models: (api) => api.get_models(),
  get_related_models: (api) => api.get_related_models(MODEL, 5),
  search_models_fts: (api) => api.search_models_fts('llama', 5, 0),
  get_library_model_metadata: (api) => api.get_library_model_metadata(MODEL),
  get_inference_settings: (api) => api.get_inference_settings(MODEL),
  update_inference_settings: (api) => api.update_inference_settings(MODEL, []),
  update_model_notes: (api) => api.update_model_notes(MODEL, 'notes'),
  set_model_category: (api) => api.set_model_category(MODEL, 'llm'),
  resolve_model_package_facts: (api) => api.resolve_model_package_facts(MODEL),
  refetch_model_metadata_from_hf: (api) => api.refetch_model_metadata_from_hf(MODEL),
  get_model_documents: (api) => api.get_model_documents(MODEL),
  get_model_prepared_files: (api) => api.get_model_prepared_files(MODEL),
  remove_model_prepared_files: (api) =>
    api.remove_model_prepared_files(MODEL, 'strata', '0123456789abcdef0123456789abcdef'),
  backfill_model_companion_files: (api) => api.backfill_model_companion_files(MODEL, true),
  backfill_library_companion_files: (api) => api.backfill_library_companion_files(true),
  scan_shared_storage: (api) => api.scan_shared_storage(),
  generate_model_migration_dry_run_report: (api) => api.generate_model_migration_dry_run_report(),
  execute_model_migration: (api) => api.execute_model_migration(),
  list_model_migration_reports: (api) => api.list_model_migration_reports(),
  delete_model_migration_report: (api) => api.delete_model_migration_report('/tmp/report.json'),
  prune_model_migration_reports: (api) => api.prune_model_migration_reports(3),
  delete_model_with_cascade: (api) => api.delete_model_with_cascade(MODEL),
  finish_retained_import: (api) => api.finish_retained_import(MODEL),
  list_library_volumes: (api) => api.list_library_volumes(),
  register_library_volume: (api) => api.register_library_volume('/media/second-drive', 'Second drive'),
  check_library_volume: (api) => api.check_library_volume('/media/second-drive'),
  unregister_library_volume: (api) => api.unregister_library_volume(ID),
  move_model_to_volume: (api) => api.move_model_to_volume(MODEL, 'primary'),
  cancel_model_move: (api) => api.cancel_model_move(MODEL),
  forget_library_volume: (api) => api.forget_library_volume(ID, 'c'),
  choose_library_volume_records: (api) => api.choose_library_volume_records(ID, 'library'),
  find_library_volumes: (api) => api.find_library_volumes(),
  open_found_library_volume: (api) => api.open_found_library_volume(ID),
  dismiss_found_library_volume: (api) => api.dismiss_found_library_volume(ID, true),
  get_link_health: (api) => api.get_link_health(null),
  clean_broken_links: (api) => api.clean_broken_links(),
  remove_orphaned_links: (api) => api.remove_orphaned_links('v1.0.0'),
  set_model_link_exclusion: (api) => api.set_model_link_exclusion(MODEL, 'llama-cpp', true),
  get_link_exclusions: (api) => api.get_link_exclusions('llama-cpp'),
  import_batch: (api) => api.import_batch([{ path: '/tmp/model.gguf', family: 'llama', official_name: 'A' }]),
  classify_model_import_paths: (api) => api.classify_model_import_paths(['/tmp/model.gguf']),
  plan_model_import: (api) => api.plan_model_import([{ path: '/tmp/model.gguf' }]),
  start_source_import: (api) => api.start_source_import({ path: '/tmp/model', repo_id: 'example/model', fetch_missing: false }),
  reidentify_imported_models: (api) => api.reidentify_imported_models(null, true),
  get_source_lookup_status: (api) => api.get_source_lookup_status(),
  lookup_hf_metadata_for_file: (api) => api.lookup_hf_metadata_for_file('model.gguf', '/tmp/model.gguf'),
  lookup_hf_metadata_for_bundle_directory: (api) => api.lookup_hf_metadata_for_bundle_directory('/tmp/model'),
  detect_sharded_sets: (api) => api.detect_sharded_sets(['/tmp/model-00001-of-00002.gguf']),
  validate_file_type: (api) => api.validate_file_type('/tmp/model.gguf'),
  get_embedded_metadata: (api) => api.get_embedded_metadata('/tmp/model.gguf'),
  search_hf_models: (api) => api.search_hf_models('llama', null, 5, 0, false, { local: 'include', session: 'find-models' }),
  get_card_media_settings: (api) => api.get_card_media_settings(),
  set_card_media_settings: (api) => api.set_card_media_settings(200_000_000, 200),
  get_hf_cache_settings: (api) => api.get_hf_cache_settings(),
  set_hf_cache_settings: (api) => api.set_hf_cache_settings(2_000_000_000),
  get_hf_download_details: (api) => api.get_hf_download_details('example/model', null),
  set_hf_token: (api) => api.set_hf_token('hf_synthetic'),
  clear_hf_token: (api) => api.clear_hf_token(),
  get_hf_auth_status: (api) => api.get_hf_auth_status(),
  set_github_token: (api) => api.set_github_token('ghp_synthetic'),
  clear_github_token: (api) => api.clear_github_token(),
  get_github_token_status: (api) => api.get_github_token_status(),
  start_model_download_from_hf: (api) => api.start_model_download_from_hf('example/model', 'llama', 'Example'),
  cancel_model_download: (api) => api.cancel_model_download('download-1'),
  pause_model_download: (api) => api.pause_model_download('download-1'),
  resume_model_download: (api) => api.resume_model_download('download-1'),
  inspect_retained_download: (api) => api.inspect_retained_download('download-1'),
  resolve_retained_download: (api) => api.resolve_retained_download({ downloadId: 'download-1', attemptId: ID,
    candidateModelId: MODEL, expectedObservation: 'a'.repeat(64), operationId: 'c3f7d104-1234-4321-abcd-bbbbbbbbbbbb',
    acceptance: 'keep_existing_local_files', acceptStorageUpgrade: true }),
  list_model_downloads: (api) => api.list_model_downloads(),
  resume_partial_download: (api) => api.resume_partial_download(MODEL, `v1:${'a'.repeat(64)}`),
  inspect_persisted_s3_imports: (api) => api.inspect_persisted_s3_imports(),
  list_s3_import_leftovers: (api) => api.list_s3_import_leftovers(),
  discard_s3_import: (api) => api.discard_s3_import(ID),
  get_s3_transfer_retry: (api) => api.get_s3_transfer_retry(ID),
  retry_s3_model_transfer: (api) => api.retry_s3_model_transfer({ operation_id: ID, credentials: null }),
  start_s3_prefix_discovery: (api) => api.start_s3_prefix_discovery({ ...S3_SOURCE, prefix: 'models/', timeout_ms: 15000 }),
  start_authenticated_s3_prefix_discovery: (api) => api.start_authenticated_s3_prefix_discovery({
    source: { ...S3_SOURCE, prefix: 'models/', timeout_ms: 15000 }, credentials: S3_CREDENTIALS }),
  get_s3_prefix_discovery: (api) => api.get_s3_prefix_discovery(ID),
  cancel_s3_prefix_discovery: (api) => api.cancel_s3_prefix_discovery(ID),
  start_s3_model_import: (api) => api.start_s3_model_import(S3_OBJECT),
  start_authenticated_s3_model_import: (api) => api.start_authenticated_s3_model_import({ source: S3_OBJECT, credentials: S3_CREDENTIALS }),
  start_s3_model_bundle_import: (api) => api.start_s3_model_bundle_import(S3_BUNDLE),
  start_authenticated_s3_model_bundle_import: (api) => api.start_authenticated_s3_model_bundle_import({ source: S3_BUNDLE, credentials: S3_CREDENTIALS }),
  get_s3_model_bundle_import: (api) => api.get_s3_model_bundle_import(ID),
  get_s3_model_import: (api) => api.get_s3_model_import(ID),
  cancel_s3_model_import: (api) => api.cancel_s3_model_import(ID),
  list_s3_sources: (api) => api.list_s3_sources(),
  create_s3_source: (api) => api.create_s3_source(S3_CONFIG, null),
  update_s3_source: (api) => api.update_s3_source(ID, S3_CONFIG, null),
  delete_s3_source: (api) => api.delete_s3_source(ID),
  start_s3_source_import: (api) => api.start_s3_source_import({ operation_id: ID, source_id: ID, family: 'fixture',
    official_name: 'Fixture', model_type: 'embedding', pipeline_tag: 'feature-extraction' }),
  start_model_conversion: (api) => api.start_model_conversion(MODEL, 'gguf_to_safetensors'),
  cancel_model_conversion: (api) => api.cancel_model_conversion('conversion-1'),
  list_model_conversions: (api) => api.list_model_conversions(),
  check_conversion_environment: (api) => api.check_conversion_environment(),
  start_conversion_setup: (api) => api.start_conversion_setup(null),
  get_conversion_setup: (api) => api.get_conversion_setup(),
  start_backend_setup: (api) => api.start_backend_setup('llama_cpp', null),
  get_backend_setup: (api) => api.get_backend_setup('llama_cpp'),
  get_backend_status: (api) => api.get_backend_status(),
};

const MALFORMED_REPLIES = ['malformed', 42, [], { unexpected_field: true }];

test('every renderer RPC method has a bridge caller and a coverage entry', () => {
  assert.deepEqual(Object.keys(BRIDGE_CALLS).sort(), [...RPC_METHOD_NAMES].sort());
});

test('each bridge call sends a request its method decodes, once', async () => {
  for (const [method, call] of Object.entries(BRIDGE_CALLS)) {
    const harness = loadPreload();
    harness.respondWith(undefined);
    await call(harness.api).catch(() => {});
    assert.equal(harness.invocations.length, 1, `${method} reaches IPC exactly once`);
    const [channel, sent, params] = harness.invocations[0];
    assert.equal(channel, 'api:call');
    assert.equal(sent, method);
    assert.doesNotThrow(() => validateApiCallPayload(sent, params), `main admits the ${method} request`);
  }
});

test('every method decodes its request and its reply (SF-01)', () => {
  for (const [method, contract] of Object.entries(RPC_METHOD_CONTRACTS)) {
    assert.equal(typeof contract.request, 'function', `${method} request decoder`);
    assert.equal(typeof contract.response, 'function', `${method} reply decoder`);
  }
});

for (const method of Object.keys(BRIDGE_CALLS)) {
  test(`${method} rejects a malformed reply without retrying`, async () => {
    for (const reply of MALFORMED_REPLIES) {
      const harness = loadPreload();
      harness.respondWith(reply);
      await assert.rejects(BRIDGE_CALLS[method](harness.api), (error) => {
        assert.equal(error.name, 'DesktopContractError', `${method} reply ${JSON.stringify(reply)}`);
        assert.match(error.message, new RegExp(`for ${method}`));
        return true;
      });
      assert.equal(harness.invocations.length, 1, `${method} never retries a rejected reply`);
    }
  });
}
