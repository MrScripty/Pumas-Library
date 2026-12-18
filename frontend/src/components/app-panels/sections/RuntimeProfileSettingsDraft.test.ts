import { describe, expect, it } from 'vitest';
import type { RuntimeProfileConfig } from '../../../types/api-runtime-profiles';
import { testRuntimeProvider } from '../../../test/runtimeProviders';
import { draftToProfile, newProfileDraft, profileToDraft } from './RuntimeProfileSettingsDraft';

const pinnedProfile: RuntimeProfileConfig = {
  profile_id: 'llama-pinned',
  provider: 'llama_cpp',
  provider_mode: 'llama_cpp_router',
  management_mode: 'managed',
  name: 'Pinned router',
  enabled: true,
  endpoint_url: null,
  port: null,
  device: { mode: 'cpu' },
  scheduler: { auto_load: true },
  runtime_version: 'b9082+cpu',
};

describe('runtime profile draft runtime_version', () => {
  it('round-trips a pinned runtime version', () => {
    const draft = profileToDraft(pinnedProfile);

    expect(draft.runtime_version).toBe('b9082+cpu');
    expect(draftToProfile(draft, testRuntimeProvider('llama_cpp')).runtime_version).toBe('b9082+cpu');
  });

  it('follows the active version when the pin is cleared or never set', () => {
    const cleared = { ...profileToDraft(pinnedProfile), runtime_version: '' };
    const unpinned = profileToDraft({ ...pinnedProfile, runtime_version: undefined });

    expect(draftToProfile(cleared, testRuntimeProvider('llama_cpp')).runtime_version).toBeNull();
    expect(unpinned.runtime_version).toBe('');
    expect(draftToProfile(unpinned, testRuntimeProvider('llama_cpp')).runtime_version).toBeNull();
    expect(newProfileDraft(testRuntimeProvider('torch')).runtime_version).toBe('');
  });

  it('defaults a new draft to the first modes the backend offers', () => {
    expect(newProfileDraft(testRuntimeProvider('torch'))).toMatchObject({
      provider: 'torch',
      provider_mode: 'torch_serve',
      management_mode: 'managed',
      device_mode: 'gpu',
    });
    expect(
      newProfileDraft({
        ...testRuntimeProvider('ollama'),
        supports_managed_profiles: false,
        device_modes: ['cpu'],
        default_device_mode: 'cpu',
      })
    ).toMatchObject({ management_mode: 'external', device_mode: 'cpu' });
  });

  it('starts on the device mode the backend chose for the installed build', () => {
    // A CPU-only Torch build: the backend narrows and picks the CPU.
    expect(
      newProfileDraft({
        ...testRuntimeProvider('torch'),
        device_modes: ['gpu', 'hybrid', 'cpu'],
        default_device_mode: 'cpu',
      }).device_mode
    ).toBe('cpu');
  });

  it('never sends a pin for an external profile', () => {
    const external = {
      ...profileToDraft(pinnedProfile),
      management_mode: 'external' as const,
      endpoint_url: 'http://127.0.0.1:18080',
    };

    expect(draftToProfile(external, testRuntimeProvider('llama_cpp')).runtime_version).toBeNull();
  });
});

describe('runtime profile draft parallel_requests', () => {
  it('round-trips the preset setting where the backend offers it', () => {
    const draft = profileToDraft({ ...pinnedProfile, scheduler: { auto_load: true, parallel_requests: 6 } });
    expect(draft.parallel_requests).toBe('6');
    expect(draftToProfile(draft, testRuntimeProvider('llama_cpp')).scheduler.parallel_requests).toBe(6);
    expect(
      draftToProfile({ ...draft, parallel_requests: '' }, testRuntimeProvider('llama_cpp')).scheduler.parallel_requests
    ).toBeNull();
  });

  it('sends none for a mode or management the backend does not offer it for', () => {
    const draft = { ...profileToDraft(pinnedProfile), parallel_requests: '3' };
    expect(
      draftToProfile({ ...draft, management_mode: 'external' }, testRuntimeProvider('llama_cpp')).scheduler
        .parallel_requests
    ).toBeNull();
    const torch = { ...newProfileDraft(testRuntimeProvider('torch')), parallel_requests: '3' };
    expect(draftToProfile(torch, testRuntimeProvider('torch')).scheduler.parallel_requests).toBeNull();
  });
});
