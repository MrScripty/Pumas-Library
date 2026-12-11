import { describe, expect, it } from 'vitest';
import { isInstallationCancellation } from './InstallDialogHelpers';

describe('isInstallationCancellation', () => {
  it('treats a cancelled outcome or a requested cancel as cancellation', () => {
    expect(isInstallationCancellation(new Error('Version installation failed: Download cancelled'), false)).toBe(true);
    expect(isInstallationCancellation(new Error('Installation canceled'), false)).toBe(true);
    expect(isInstallationCancellation(new Error('anything'), true)).toBe(true);
  });

  it('keeps a refusal that only mentions cancelling as an error', () => {
    const refusal = new Error(
      'llama-cpp b1234+cpu is already being installed, and llama-cpp installs one version at a time. '
      + 'Follow or cancel it in Downloads, then try again.'
    );
    expect(isInstallationCancellation(refusal, false)).toBe(false);
  });
});
