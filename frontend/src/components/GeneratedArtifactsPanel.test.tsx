import { fireEvent, render, screen, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { GeneratedArtifactsPanel } from './GeneratedArtifactsPanel';

const listArtifacts = vi.fn<() => Promise<unknown>>();
const deleteArtifact = vi.fn<(id: string) => Promise<unknown>>();
const saveArtifact = vi.fn<(id: string, name?: string | null) => Promise<unknown>>();

vi.mock('../api/adapter', () => ({
  isAPIAvailable: () => true,
  api: {
    list_generated_artifacts: () => listArtifacts(),
    delete_generated_artifact: (id: string) => deleteArtifact(id),
    save_generated_artifact: (id: string, name?: string | null) => saveArtifact(id, name),
  },
}));

const ID = 'e'.repeat(32);
const listing = {
  artifacts: [{ id: ID, media_type: 'video/webm', bytes: 2_000_000, sha256: 'f'.repeat(64), file: 'video.webm', created_unix: 1_700_000_000,
    facts: { capability: 'video_generation', model: 'ltx-video' } }],
  total_bytes: 2_000_000,
  retention: { max_bytes: 10_000_000_000, max_bytes_source: 'default', max_age_seconds: 2_592_000, max_age_source: 'setting' },
  recent_evictions: [{ id: 'a'.repeat(32), media_type: 'model/gltf-binary', bytes: 1_000, created_unix: 1_600_000_000, evicted_unix: 1_700_000_100, reason: 'age' }],
};

beforeEach(() => {
  vi.resetAllMocks();
});

describe('GeneratedArtifactsPanel', () => {
  it('shows kept files, retention limits and recent evictions', async () => {
    listArtifacts.mockResolvedValue(listing);
    render(<GeneratedArtifactsPanel />);
    fireEvent.click(screen.getByRole('button', { name: /Generated files/ }));
    const files = await screen.findByRole('list', { name: 'Generated files' });
    expect(files).toHaveTextContent('video.webm');
    expect(files).toHaveTextContent('video generation · ltx-video');
    expect(screen.getByText(/kept for 30 days \(set in the environment\)/)).toBeInTheDocument();
    expect(screen.getByRole('list', { name: 'Recently removed' })).toHaveTextContent('by the age limit');
    fireEvent.click(within(files).getByRole('button', { name: 'Play' }));
    expect(screen.getByLabelText('Play video.webm')).toHaveAttribute('src', `pumas-artifact://${ID}`);
  });

  it('says why a limit is not in force', async () => {
    listArtifacts.mockResolvedValue({ ...listing, retention: { ...listing.retention, max_bytes: null, max_bytes_source: null,
      max_bytes_unavailable_reason: 'PUMAS_GENERATED_ARTIFACTS_MAX_BYTES is not a byte count' } });
    render(<GeneratedArtifactsPanel />);
    fireEvent.click(screen.getByRole('button', { name: /Generated files/ }));
    expect(await screen.findByText(/Size limit not in force: PUMAS_GENERATED_ARTIFACTS_MAX_BYTES is not a byte count/)).toBeInTheDocument();
  });

  it('deletes only after confirmation and shows a refusal reason', async () => {
    listArtifacts.mockResolvedValue(listing);
    deleteArtifact.mockResolvedValue({ error: { code: 'artifact_store_unavailable', message: 'the generated-artifact store could not be changed: permission denied' } });
    render(<GeneratedArtifactsPanel />);
    fireEvent.click(screen.getByRole('button', { name: /Generated files/ }));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete video.webm' }));
    expect(deleteArtifact).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
    expect(await screen.findByText(/could not be changed: permission denied/)).toBeInTheDocument();
    expect(deleteArtifact).toHaveBeenCalledWith(ID);
  });

  it('shows the store refusal when the listing cannot be read', async () => {
    listArtifacts.mockResolvedValue({ error: { code: 'artifact_store_unavailable', message: 'the generated-artifact store could not be read: permission denied' } });
    render(<GeneratedArtifactsPanel />);
    fireEvent.click(screen.getByRole('button', { name: /Generated files/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent('could not be read: permission denied');
  });
});
