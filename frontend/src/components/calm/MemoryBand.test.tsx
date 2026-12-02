import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { SystemResources } from '../../types/apps';
import type { ServedModelStatus } from '../../types/api-serving';
import { MemoryBand } from './MemoryBand';
import { groupLibrary } from '../LocalModelsList';
import { projectServingState } from '../modelServingState';

const GIB = 1024 ** 3;
const resources: SystemResources = {
  cpu: { usage: 12 },
  gpu: { usage: 40, memory: 10 * GIB, memory_total: 24 * GIB },
  ram: { usage: 50, total: 64 * GIB },
  disk: { usage: 10, total: 100, free: 90 },
};

function served(overrides: Partial<ServedModelStatus>): ServedModelStatus {
  return {
    model_id: 'llm/a',
    provider: 'llama_cpp',
    profile_id: 'p',
    load_state: 'loaded',
    device_mode: 'gpu',
    keep_loaded: true,
    memory_bytes: 6 * GIB,
    ...overrides,
  };
}

describe('MemoryBand', () => {
  it('draws one focusable segment per loaded model that reports memory and finds its row', () => {
    const onFocusModel = vi.fn();
    render(
      <div className="calm">
        <MemoryBand
          resources={resources}
          served={[served({}), served({ model_id: 'llm/b', device_mode: 'hybrid' })]}
          engineNames={new Map([['llama_cpp', 'llama.cpp']])}
          modelNames={new Map([['llm/a', 'Model A']])}
          preview={null}
          onFocusModel={onFocusModel}
        />
      </div>
    );
    expect(screen.getByRole('group', { name: 'GPU memory: 10 GB of 24 GB used' })).toBeInTheDocument();
    const segment = screen.getByRole('button', { name: 'Model A on llama.cpp: 6.0 GB. Show in library' });
    fireEvent.click(segment);
    expect(onFocusModel).toHaveBeenCalledWith('llm/a');
    // The split placement is not attributed: no guessed segment for llm/b.
    expect(screen.queryByRole('button', { name: /llm\/b/ })).not.toBeInTheDocument();
    expect(screen.getByLabelText('GPU 40 percent busy, CPU 12 percent busy')).toBeInTheDocument();
  });

  it('marks a preview that would not fit', () => {
    render(
      <div className="calm">
        <MemoryBand
          resources={resources}
          served={[]}
          engineNames={new Map()}
          modelNames={new Map()}
          preview={{ provider: 'llama_cpp', modelName: 'Big', vramBytes: 20 * GIB, ramBytes: 0 }}
          onFocusModel={vi.fn()}
        />
      </div>
    );
    const bar = screen.getByRole('group', { name: /Big would add 20 GB and does not fit/ });
    expect(bar).toHaveClass('over');
  });

  it('says when no sample has arrived instead of drawing empty bars', () => {
    render(<MemoryBand resources={undefined} served={[]} engineNames={new Map()} modelNames={new Map()} preview={null} onFocusModel={vi.fn()} />);
    expect(screen.getByText('Waiting for the first memory sample.')).toBeInTheDocument();
  });
});

describe('groupLibrary', () => {
  const groups = [
    { category: 'llm', models: [{ id: 'a', name: 'A', category: 'llm' }, { id: 'b', name: 'B', category: 'llm' }] },
    { category: 'embedding', models: [{ id: 'c', name: 'C', category: 'embedding', isDownloading: true }] },
  ];
  const serving = projectServingState([served({ model_id: 'b' })], [], { kind: 'known', rows: [] });

  it('puts starred models first and leaves them out of their kind group', () => {
    const result = groupLibrary(groups, 'all', new Set(['b']), serving);
    expect(result.map((group) => [group.title, group.models.map((model) => model.id)])).toEqual([
      ['Starred', ['b']],
      ['Language models', ['a']],
      ['Embedding', ['c']],
    ]);
  });

  it('shows running, downloading or one kind for the chips', () => {
    expect(groupLibrary(groups, 'running', new Set(), serving)[0]?.models.map((model) => model.id)).toEqual(['b']);
    expect(groupLibrary(groups, 'downloads', new Set(), serving)[0]?.models.map((model) => model.id)).toEqual(['c']);
    expect(groupLibrary(groups, { kind: 'embedding' }, new Set(), serving)[0]?.title).toBe('Embedding');
    expect(groupLibrary(groups, { kind: 'audio' }, new Set(), serving)).toEqual([]);
  });
});
