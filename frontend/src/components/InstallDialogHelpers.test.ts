import { describe, expect, it } from 'vitest';
import { isInstallationCancellation } from './InstallDialogHelpers';

describe('isInstallationCancellation', () => {
  it('treats a cancelled outcome or a requested cancel as cancellation', () => {
    expect(isInstallationCancellation(new Error('Version installation failed: Download cancelled'), false)).toBe(true);
    expect(isInstallationCancellation(new Error('Installation canceled'), false)).toBe(true);
    expect(isInstallationCancellation(new Error('anything'), true)).toBe(true);
  });

  it('keeps a refusal that only mentions cancelling as an error', () => {
    for (const refusal of [
      'Version installation failed: llama-cpp b1234+cpu is stopping after a cancel request. '
        + 'Try again when it has stopped.',
      'Follow or cancel it in Downloads, then try again.',
    ]) {
      expect(isInstallationCancellation(new Error(refusal), false)).toBe(false);
    }
  });
});
