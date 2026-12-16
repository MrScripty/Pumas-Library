import { existsSync, readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { decodeRuntimeProvidersOutcome } from '@pumas/desktop-contract';
import { monochromeMarkUrl, projectEngines } from '../src/components/calm/engines';
import { ValidationError } from '../src/errors';
import { modeLabel, providerLabel } from '../src/utils/runtimeProviderDescriptors';

const fixturePath = process.env['PUMAS_DESKTOP_CONTRACT_FIXTURES'];
if (!fixturePath) throw new ValidationError('Actual desktop producer fixtures are required; run test:desktop-contract.', 'producer-fixtures');
const fixture: unknown = JSON.parse(readFileSync(fixturePath, 'utf8'));
if (typeof fixture !== 'object' || fixture === null) {
  throw new ValidationError('Invalid producer fixture envelope.', 'producer-fixtures');
}
const decoded = decodeRuntimeProvidersOutcome((fixture as Record<string, unknown>)['runtime_providers']);
if (decoded.status !== 'valid') throw new ValidationError('Producer runtime providers did not decode.', 'producer-fixtures');
const { providers } = decoded.value;

describe('runtime provider presentation from the producer registry', () => {
  it('names providers and modes as the backend manifests do', () => {
    expect(providerLabel(providers, 'llama_cpp')).toBe('llama.cpp');
    expect(providerLabel(providers, 'onnx_runtime')).toBe('ONNX Runtime');
    const llama = providers.find((entry) => entry.provider === 'llama_cpp');
    expect(modeLabel(llama, 'llama_cpp_router')).toBe('Router');
    expect(modeLabel(llama, 'llama_cpp_dedicated')).toBe('Dedicated');
  });

  it('draws the same engine images the calm shell drew before the backend named them', () => {
    const engines = projectEngines({
      providers,
      profiles: [],
      statuses: [],
      servedModels: [],
      installedVersionsByAppId: {},
      legacyIconStates: {},
    });
    // Before ADR 0014 phase 1 the shell resolved these from its own table and
    // `./{appId}-icon.svg`; trellis.cpp and Strata had no shipped file and so
    // showed their monogram, which a missing image now draws directly.
    const expected: Record<string, string | null> = {
      ollama: './ollama-icon.svg',
      llama_cpp: './llama-cpp-icon.svg',
      onnx_runtime: './onnx-runtime-icon.svg',
      torch: './torch-icon.svg',
      basalt: './basalt-icon.svg',
      trellis_cpp: null,
      strata: null,
    };
    expect(engines.length).toBeGreaterThan(0);
    for (const engine of engines) {
      expect(engine.iconSrc, engine.provider).toBe(expected[engine.provider]);
      if (engine.iconSrc) {
        expect(existsSync(resolve('public', engine.iconSrc)), engine.iconSrc).toBe(true);
      }
    }
    const marks = engines.filter((engine) => engine.iconSrc && monochromeMarkUrl(engine.iconSrc));
    expect(marks.map((engine) => engine.provider)).toEqual(['ollama', 'llama_cpp', 'onnx_runtime']);
  });
});
