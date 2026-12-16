import { describe, expect, it } from 'vitest';
import { torchEvidenceLabel, torchExtrasLabel, torchInstalledSummary } from './torch-install';
import type { TorchInstalledConfig } from './torch-install';

const installed: TorchInstalledConfig = {
  tag: 'v2.15.0', build: 'cu130', python: 'python3.12', adapter: 'none', extras: [],
  qualification: 'qualified', capabilities: [],
};

describe('torchInstalledSummary', () => {
  it('names what the runtime serves', () => {
    expect(torchInstalledSummary({
      ...installed,
      capabilities: [
        { name: 'text', status: 'available', reason: null },
        { name: 'cohere_asr', status: 'available', reason: null },
        { name: 'image', status: 'unavailable', reason: 'No compatible binary wheel for torchvision' },
      ],
    })).toBe('cu130 · python3.12 · general · serves text, cohere asr');
  });

  it('distinguishes failed checks from checks that never ran', () => {
    expect(torchInstalledSummary({
      ...installed,
      capabilities: [
        { name: 'text', status: 'unavailable', reason: 'No module named transformers' },
        { name: 'audio', status: 'unknown', reason: 'Probed before modality probing' },
      ],
    })).toBe('cu130 · python3.12 · general · no capability imports (text unavailable)');
    expect(torchInstalledSummary({
      ...installed,
      capabilities: [{ name: 'text', status: 'unknown', reason: 'Probed before modality probing' }],
    })).toBe('cu130 · python3.12 · general · capabilities unchecked');
  });

  it('carries no qualification label, whatever the deprecated field says', () => {
    const summary = torchInstalledSummary({ ...installed, qualification: 'unverified' });
    expect(summary).not.toMatch(/qualified|unverified|verified/);
  });

  it('labels extras and runtimes that record none', () => {
    expect(torchExtrasLabel([])).toBe('general');
    expect(torchExtrasLabel(['nunchaku'])).toBe('nunchaku');
    expect(torchExtrasLabel(null)).toBe('unknown extras');
  });
});

describe('torchEvidenceLabel', () => {
  it('shows the verified record a runtime matches and nothing without one', () => {
    expect(torchEvidenceLabel(installed)).toBeNull();
    expect(torchEvidenceLabel({
      ...installed,
      evidence: {
        tag: 'v2.15.0', build: 'cu130', python: 'python3.12', extras: [],
        verifiedOn: '2026-09-23', scope: 'CUDA execution; no model loaded',
      },
    })).toBe('Matches the combination tested as working on 2026-09-23');
  });
});
