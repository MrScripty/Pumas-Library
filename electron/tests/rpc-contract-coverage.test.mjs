// SF-01: every RPC method the desktop bridge calls decodes its request and its
// reply with an exported declaration. These tests cross the compiled, bundled
// preload (the renderer's real boundary) with a stubbed `ipcRenderer`.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import { RPC_METHOD_NAMES, undeclaredRpcContracts } from '../dist/rpc-method-registry.js';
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
  get_network_status: (api) => api.get_network_status(),
  get_library_status: (api) => api.get_library_status(),
  get_plugins: (api) => api.get_plugins(),
  open_path: (api) => api.open_path('/tmp/models'),
  open_active_install: (api) => api.open_active_install('ollama'),
  get_runtime_providers: (api) => api.get_runtime_providers(),
  get_model_run_options: (api) => api.get_model_run_options(MODEL),
  get_runtime_profiles_snapshot: (api) => api.get_runtime_profiles_snapshot(),
  upsert_runtime_profile: (api) => api.upsert_runtime_profile({ profile_id: 'ollama-default' }),
  delete_runtime_profile: (api) => api.delete_runtime_profile('ollama-default'),
  set_model_runtime_route: (api) => api.set_model_runtime_route({ provider: 'ollama', model_id: MODEL }),
  clear_model_runtime_route: (api) => api.clear_model_runtime_route('ollama', MODEL),
  launch_runtime_profile: (api) => api.launch_runtime_profile('ollama-default'),
  stop_runtime_profile: (api) => api.stop_runtime_profile('ollama-default'),
  stop_runtime_profile_if_generation: (api) => api.stop_runtime_profile_if_generation('ollama-default', '1'),
  get_serving_status: (api) => api.get_serving_status(),
  validate_model_serving_config: (api) => api.validate_model_serving_config({ model_id: MODEL }),
  serve_model: (api) => api.serve_model({ model_id: MODEL }),
  unserve_model: (api) => api.unserve_model({ model_id: MODEL }),
  run_model_operation: (api) => api.run_model_operation({ operation: 'chat' }),
  get_model_capabilities: (api) => api.get_model_capabilities(MODEL, null),
  list_generated_artifacts: (api) => api.list_generated_artifacts(),
  delete_generated_artifact: (api) => api.delete_generated_artifact('artifact-1'),
  launch_ollama: (api) => api.launch_ollama(),
  stop_ollama: (api) => api.stop_ollama(),
  launch_torch: (api) => api.launch_torch(),
  stop_torch: (api) => api.stop_torch(),
  ollama_list_models: (api) => api.ollama_list_models('http://127.0.0.1:11434'),
  ollama_create_model: (api) => api.ollama_create_model(MODEL, 'example', 'http://127.0.0.1:11434'),
  ollama_delete_model: (api) => api.ollama_delete_model('example', 'http://127.0.0.1:11434'),
  ollama_load_model: (api) => api.ollama_load_model('example', 'http://127.0.0.1:11434'),
  ollama_unload_model: (api) => api.ollama_unload_model('example', 'http://127.0.0.1:11434'),
  ollama_list_running: (api) => api.ollama_list_running('http://127.0.0.1:11434'),
  get_available_versions: (api) => api.get_available_versions(false, 'ollama'),
  get_installed_versions: (api) => api.get_installed_versions('ollama'),
  get_active_version: (api) => api.get_active_version('ollama'),
  get_default_version: (api) => api.get_default_version('ollama'),
  set_default_version: (api) => api.set_default_version('v1.0.0', 'ollama'),
  switch_version: (api) => api.switch_version('v1.0.0', 'ollama'),
  install_version: (api) => api.install_version('v1.0.0', 'ollama'),
  remove_version: (api) => api.remove_version('v1.0.0', 'ollama'),
  cancel_installation: (api) => api.cancel_installation('ollama'),
  get_installation_progress: (api) => api.get_installation_progress('ollama'),
  get_version_status: (api) => api.get_version_status('ollama'),
  get_version_info: (api) => api.get_version_info('v1.0.0', 'ollama'),
  get_github_cache_status: (api) => api.get_github_cache_status('ollama'),
  calculate_release_size: (api) => api.calculate_release_size('v1.0.0', false, 'ollama'),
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
  resolve_model_package_facts_summary: (api) => api.resolve_model_package_facts_summary(MODEL),
  model_package_facts_summary_snapshot: (api) => api.model_package_facts_summary_snapshot(5, 0),
  list_model_library_updates_since: (api) => api.list_model_library_updates_since('model-library-updates:1', 5),
  resolve_pumas_model_ref: (api) => api.resolve_pumas_model_ref(MODEL),
  refetch_model_metadata_from_hf: (api) => api.refetch_model_metadata_from_hf(MODEL),
  get_model_documents: (api) => api.get_model_documents(MODEL),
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
  get_link_health: (api) => api.get_link_health(null),
  clean_broken_links: (api) => api.clean_broken_links(),
  remove_orphaned_links: (api) => api.remove_orphaned_links('v1.0.0'),
  get_file_link_count: (api) => api.get_file_link_count('/tmp/model.gguf'),
  check_files_writable: (api) => api.check_files_writable(['/tmp/model.gguf']),
  set_model_link_exclusion: (api) => api.set_model_link_exclusion(MODEL, 'ollama', true),
  get_link_exclusions: (api) => api.get_link_exclusions('ollama'),
  import_batch: (api) => api.import_batch([{ path: '/tmp/model.gguf', family: 'llama', official_name: 'A' }]),
  import_external_diffusers_directory: (api) => api.import_external_diffusers_directory({ path: '/tmp/model' }),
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
  search_hf_models: (api) => api.search_hf_models('llama', null, 5),
  get_hf_download_details: (api) => api.get_hf_download_details('example/model', null),
  set_hf_token: (api) => api.set_hf_token('hf_synthetic'),
  clear_hf_token: (api) => api.clear_hf_token(),
  get_hf_auth_status: (api) => api.get_hf_auth_status(),
  start_model_download_from_hf: (api) => api.start_model_download_from_hf('example/model', 'llama', 'Example'),
  get_model_download_status: (api) => api.get_model_download_status('download-1'),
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

/**
 * Methods whose request or reply is not yet decoded with an exported
 * declaration (SF-01). Closing SF-01 empties both lists.
 */
const OPEN_REQUESTS = [
  'check_launcher_updates',
  'open_path',
  'open_active_install',
  'upsert_runtime_profile',
  'delete_runtime_profile',
  'set_model_runtime_route',
  'clear_model_runtime_route',
  'launch_runtime_profile',
  'stop_runtime_profile',
  'validate_model_serving_config',
  'serve_model',
  'unserve_model',
  'run_model_operation',
  'get_model_capabilities',
  'delete_generated_artifact',
  'ollama_list_models',
  'ollama_create_model',
  'ollama_delete_model',
  'ollama_load_model',
  'ollama_unload_model',
  'ollama_list_running',
  'get_available_versions',
  'get_installed_versions',
  'get_active_version',
  'get_default_version',
  'remove_version',
  'cancel_installation',
  'get_installation_progress',
  'get_version_status',
  'get_version_info',
  'get_github_cache_status',
  'calculate_release_size',
  'get_related_models',
  'set_model_category',
  'model_package_facts_summary_snapshot',
  'list_model_library_updates_since',
  'resolve_pumas_model_ref',
  'refetch_model_metadata_from_hf',
  'get_model_documents',
  'backfill_model_companion_files',
  'backfill_library_companion_files',
  'generate_model_migration_dry_run_report',
  'execute_model_migration',
  'list_model_migration_reports',
  'delete_model_migration_report',
  'prune_model_migration_reports',
  'get_link_health',
  'remove_orphaned_links',
  'get_file_link_count',
  'check_files_writable',
  'set_model_link_exclusion',
  'get_link_exclusions',
  'import_external_diffusers_directory',
  'classify_model_import_paths',
  'plan_model_import',
  'start_source_import',
  'reidentify_imported_models',
  'get_source_lookup_status',
  'lookup_hf_metadata_for_file',
  'lookup_hf_metadata_for_bundle_directory',
  'detect_sharded_sets',
  'validate_file_type',
  'get_embedded_metadata',
  'search_hf_models',
  'start_model_download_from_hf',
  'start_model_conversion',
  'cancel_model_conversion',
];
const OPEN_REPLIES = [
  'get_disk_space',
  'get_launcher_version',
  'check_launcher_updates',
  'get_plugins',
  'open_path',
  'open_active_install',
  'upsert_runtime_profile',
  'delete_runtime_profile',
  'set_model_runtime_route',
  'clear_model_runtime_route',
  'launch_runtime_profile',
  'stop_runtime_profile',
  'validate_model_serving_config',
  'serve_model',
  'unserve_model',
  'run_model_operation',
  'get_model_capabilities',
  'list_generated_artifacts',
  'delete_generated_artifact',
  'ollama_list_models',
  'ollama_create_model',
  'ollama_delete_model',
  'ollama_load_model',
  'ollama_unload_model',
  'ollama_list_running',
  'calculate_release_size',
  'get_related_models',
  'resolve_model_package_facts',
  'resolve_model_package_facts_summary',
  'model_package_facts_summary_snapshot',
  'list_model_library_updates_since',
  'resolve_pumas_model_ref',
  'refetch_model_metadata_from_hf',
  'get_model_documents',
  'backfill_model_companion_files',
  'backfill_library_companion_files',
  'scan_shared_storage',
  'generate_model_migration_dry_run_report',
  'execute_model_migration',
  'list_model_migration_reports',
  'delete_model_migration_report',
  'prune_model_migration_reports',
  'delete_model_with_cascade',
  'clean_broken_links',
  'remove_orphaned_links',
  'get_file_link_count',
  'check_files_writable',
  'set_model_link_exclusion',
  'get_link_exclusions',
  'import_batch',
  'import_external_diffusers_directory',
  'classify_model_import_paths',
  'plan_model_import',
  'start_source_import',
  'reidentify_imported_models',
  'get_source_lookup_status',
  'lookup_hf_metadata_for_file',
  'lookup_hf_metadata_for_bundle_directory',
  'detect_sharded_sets',
  'validate_file_type',
  'get_embedded_metadata',
  'set_hf_token',
  'clear_hf_token',
  'get_hf_auth_status',
];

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

test('the SF-01 open lists match the contracts still lacking a declaration', () => {
  const open = undeclaredRpcContracts();
  assert.deepEqual([...open.request].sort(), [...OPEN_REQUESTS].sort());
  assert.deepEqual([...open.response].sort(), [...OPEN_REPLIES].sort());
});

for (const method of Object.keys(BRIDGE_CALLS)) {
  if (OPEN_REPLIES.includes(method)) continue;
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
