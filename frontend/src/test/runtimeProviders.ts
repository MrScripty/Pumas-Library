import { ValidationError } from '../errors';
import type {
  RuntimeProviderId,
  RuntimeProviderInfo,
  RuntimeProvidersResponse,
} from '../types/api-runtime-profiles';

/**
 * Test double of the backend's `get_runtime_providers` answer for the built-in
 * registry. Production code never reads this; it asks the backend.
 */
export const TEST_RUNTIME_PROVIDERS: RuntimeProviderInfo[] = [
  {
    provider: 'ollama',
    display_name: 'Ollama',
    description: 'Local LLM runtime and model server',
    engine_image: 'ollama-icon.svg',
    provider_mode_labels: [{ provider_mode: 'ollama_serve', label: 'Serve' }],
    app_id: 'ollama',
    version_managed: true,
    provider_modes: ['ollama_serve'],
    device_modes: ['auto', 'cpu', 'gpu', 'hybrid'],
    default_device_mode: 'auto',
    default_device_mode_reason: "The installed runtime records no device support, so the default follows the runtime's declared device order.",
    supports_managed_profiles: true,
    supports_external_profiles: true,
    artifact_formats: ['gguf'],
    serving_tasks: ['chat', 'completion', 'embedding'],
    launch_on_serve_modes: [],
    request_controls: [{ provider_mode: 'ollama_serve', controls: [] }],
    preset_parallel_requests: [
      {
        provider_mode: 'ollama_serve',
        scope: 'preset',
        default_slots: 1,
        maximum: null,
        description: 'Requests Ollama serves at once for each model it loads (OLLAMA_NUM_PARALLEL).',
      },
    ],
  },
  {
    provider: 'llama_cpp',
    display_name: 'llama.cpp',
    description: 'Native GGUF runtime and OpenAI-compatible model server',
    engine_image: 'llama-cpp-icon.svg',
    provider_mode_labels: [{ provider_mode: 'llama_cpp_router', label: 'Router' }, { provider_mode: 'llama_cpp_dedicated', label: 'Dedicated' }],
    app_id: 'llama-cpp',
    version_managed: true,
    provider_modes: ['llama_cpp_router', 'llama_cpp_dedicated'],
    device_modes: ['auto', 'cpu', 'gpu', 'specific_device'],
    default_device_mode: 'auto',
    default_device_mode_reason: "The installed runtime records no device support, so the default follows the runtime's declared device order.",
    supports_managed_profiles: true,
    supports_external_profiles: true,
    artifact_formats: ['gguf'],
    serving_tasks: ['chat', 'completion', 'embedding', 'reranking', 'image_to_text', 'decision'],
    launch_on_serve_modes: ['llama_cpp_router', 'llama_cpp_dedicated'],
    request_controls: [
      { provider_mode: 'llama_cpp_router', controls: ['context_size'] },
      {
        provider_mode: 'llama_cpp_dedicated',
        controls: [
          'device_mode',
          'device_id',
          'gpu_layers',
          'tensor_split',
          'context_size',
          'cpu_moe_layers',
          'parallel_requests',
        ],
      },
    ],
    preset_parallel_requests: [
      {
        provider_mode: 'llama_cpp_router',
        scope: 'preset',
        default_slots: 4,
        maximum: null,
        description: 'Requests the router serves at once for each model.',
      },
      {
        provider_mode: 'llama_cpp_dedicated',
        scope: 'per_run',
        default_slots: null,
        maximum: null,
        description: 'Requests this preset’s llama.cpp serves at once when a run does not choose.',
      },
    ],
  },
  {
    provider: 'onnx_runtime',
    display_name: 'ONNX Runtime',
    description: 'Downloaded ONNX Runtime, hosted per profile, for ONNX embeddings',
    engine_image: 'onnx-runtime-icon.svg',
    provider_mode_labels: [{ provider_mode: 'onnx_serve', label: 'Serve' }],
    app_id: 'onnx-runtime',
    version_managed: true,
    provider_modes: ['onnx_serve'],
    device_modes: ['auto', 'cpu', 'gpu'],
    default_device_mode: 'auto',
    default_device_mode_reason: "The installed runtime records no device support, so the default follows the runtime's declared device order.",
    supports_managed_profiles: true,
    supports_external_profiles: false,
    artifact_formats: ['onnx'],
    serving_tasks: ['embedding', 'reranking'],
    launch_on_serve_modes: [],
    request_controls: [{ provider_mode: 'onnx_serve', controls: [] }],
    preset_parallel_requests: [],
  },
  {
    provider: 'torch',
    display_name: 'Torch',
    description: 'PyTorch runtime for Transformers and Diffusers models, served through the Pumas gateway',
    engine_image: 'torch-icon.svg',
    provider_mode_labels: [{ provider_mode: 'torch_serve', label: 'Serve' }],
    app_id: 'torch',
    version_managed: true,
    provider_modes: ['torch_serve'],
    device_modes: ['gpu', 'hybrid', 'cpu'],
    default_device_mode: 'gpu',
    default_device_mode_reason: "The installed runtime records no device support, so the default follows the runtime's declared device order.",
    supports_managed_profiles: true,
    supports_external_profiles: false,
    artifact_formats: ['safetensors'],
    serving_tasks: ['image_generation', 'embedding', 'reranking'],
    launch_on_serve_modes: ['torch_serve'],
    request_controls: [{ provider_mode: 'torch_serve', controls: [] }],
    preset_parallel_requests: [],
  },
];

export function testRuntimeProvider(provider: RuntimeProviderId): RuntimeProviderInfo {
  const info = TEST_RUNTIME_PROVIDERS.find((entry) => entry.provider === provider);
  if (!info) {
    throw new ValidationError(`No test runtime provider ${provider}`, 'provider');
  }
  return info;
}

export function testRuntimeProvidersResponse(
  providers: RuntimeProviderInfo[] = TEST_RUNTIME_PROVIDERS
): RuntimeProvidersResponse {
  return { success: true, providers };
}
