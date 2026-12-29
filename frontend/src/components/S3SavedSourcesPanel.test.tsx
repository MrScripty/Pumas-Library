import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { S3ImportOutcome } from '@pumas/desktop-contract';
import type { S3SavedSource, S3SourcesOutcome } from '../types/api-s3-sources';
import { IMPORT_POLL_MS, S3SavedSourcesPanel } from './S3SavedSourcesPanel';

const bridge = vi.hoisted(() => ({
  list: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
  create: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
  update: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
  remove: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
  startImport: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
  getImport: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
  cancelImport: vi.fn<(...args: unknown[]) => Promise<unknown>>(),
}));

vi.mock('../api/adapter', () => ({
  isAPIAvailable: () => true,
  api: {
    list_s3_sources: () => bridge.list(),
    create_s3_source: (...args: unknown[]) => bridge.create(...args),
    update_s3_source: (...args: unknown[]) => bridge.update(...args),
    delete_s3_source: (...args: unknown[]) => bridge.remove(...args),
    start_s3_source_import: (...args: unknown[]) => bridge.startImport(...args),
    get_s3_model_import: (...args: unknown[]) => bridge.getImport(...args),
    cancel_s3_model_import: (...args: unknown[]) => bridge.cancelImport(...args),
  },
}));

const SOURCE_ID = '00000000-0000-4000-8000-000000000001';
const keychainSource: S3SavedSource = {
  id: SOURCE_ID,
  name: 'Team models',
  uri: 's3://team-bucket/models',
  endpoint: null,
  region: 'eu-west-1',
  addressing: null,
  allow_loopback_http: false,
  credentials: { mode: 'keychain' },
  has_stored_secret: true,
};
const anonymousSource: S3SavedSource = {
  ...keychainSource,
  id: '00000000-0000-4000-8000-000000000002',
  name: 'Public models',
  uri: 's3://public-bucket/models',
  region: null,
  credentials: { mode: 'anonymous' },
  has_stored_secret: false,
};

function listed(sources: S3SavedSource[], keychain: Extract<S3SourcesOutcome, { status: 'listed' }>['keychain'] = { status: 'available' }): S3SourcesOutcome {
  return { status: 'listed', sources, keychain };
}

async function openPanel() {
  render(<S3SavedSourcesPanel onImported={onImported} />);
  fireEvent.click(screen.getByRole('button', { name: /Saved S3 sources/ }));
  await screen.findByText(/OS keychain/);
}

const onImported = vi.fn();

beforeEach(() => {
  vi.clearAllMocks();
  bridge.list.mockResolvedValue(listed([keychainSource, anonymousSource]));
});

afterEach(() => {
  vi.useRealTimers();
});

describe('S3SavedSourcesPanel', () => {
  it('lists sources with their credential mode and keychain state, never a secret', async () => {
    await openPanel();
    expect(screen.getByRole('button', { name: /Saved S3 sources/ })).toHaveAttribute('aria-expanded', 'true');
    // openPanel() waits only for the static keychain note.
    const list = await screen.findByRole('list', { name: 'Saved S3 sources' });
    expect(within(list).getByText('Team models')).toBeInTheDocument();
    expect(within(list).getByText(/Keys in the OS keychain · Keys stored in the keychain/)).toBeInTheDocument();
    expect(within(list).getByText('Anonymous (public bucket)')).toBeInTheDocument();
    expect(screen.getByText('The OS keychain is available for source keys.')).toBeInTheDocument();
    expect(screen.getByText('2 sources')).toBeInTheDocument();
  });

  it('shows an unavailable keychain with its reason', async () => {
    bridge.list.mockResolvedValue(listed([], { status: 'unavailable', reason: 'no Secret Service is running' }));
    await openPanel();
    expect(screen.getByText(/No OS keychain: no Secret Service is running/)).toHaveTextContent(
      'anonymous, credential-chain and profile sources still work'
    );
    expect(screen.getByText('No saved sources yet.')).toBeInTheDocument();
  });

  it('creates a keychain source with its keys and clears the key fields', async () => {
    let finish: (value: S3SourcesOutcome) => void = () => {};
    bridge.create.mockReturnValue(new Promise<S3SourcesOutcome>((resolve) => { finish = resolve; }));
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Add a source' }));
    const form = screen.getByRole('form', { name: 'New S3 source' });
    fireEvent.change(within(form).getByLabelText('Name'), { target: { value: 'Mine' } });
    fireEvent.change(within(form).getByLabelText(/S3 URI/), { target: { value: 's3://mine/prefix' } });
    fireEvent.change(within(form).getByLabelText('Credentials'), { target: { value: 'keychain' } });
    const access = within(form).getByLabelText('Access key ID');
    const secret = within(form).getByLabelText('Secret access key');
    expect(secret).toHaveAttribute('type', 'password');
    fireEvent.change(access, { target: { value: 'synthetic-key' } });
    fireEvent.change(secret, { target: { value: 'synthetic-secret' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Add source' }));
    expect(bridge.create).toHaveBeenCalledWith(
      {
        name: 'Mine',
        uri: 's3://mine/prefix',
        endpoint: null,
        region: null,
        addressing: null,
        allow_loopback_http: false,
        credentials: { mode: 'keychain' },
      },
      { access_key_id: 'synthetic-key', secret_access_key: 'synthetic-secret' }
    );
    expect(access).toHaveValue('');
    expect(secret).toHaveValue('');
    await act(async () => finish({ status: 'saved', source: { ...keychainSource, id: SOURCE_ID } }));
    await waitFor(() => expect(bridge.list).toHaveBeenCalledTimes(2));
    expect(document.body.textContent).not.toContain('synthetic-secret');
  });

  it('edits without keys and sends no credentials, keeping the stored secret', async () => {
    bridge.update.mockResolvedValue({ status: 'saved', source: keychainSource });
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Edit Team models' }));
    const form = screen.getByRole('form', { name: 'Edit Team models' });
    expect(within(form).getByText(/Keys are stored in the keychain/)).toBeInTheDocument();
    fireEvent.change(within(form).getByLabelText('Name'), { target: { value: 'Team weights' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Save source' }));
    await waitFor(() => expect(bridge.update).toHaveBeenCalled());
    expect(bridge.update).toHaveBeenCalledWith(
      SOURCE_ID,
      expect.objectContaining({ name: 'Team weights', region: 'eu-west-1', credentials: { mode: 'keychain' } }),
      null
    );
  });

  it('shows a refusal reason verbatim', async () => {
    bridge.create.mockResolvedValue({
      status: 'rejected',
      error: { code: -32602, class: 'invalid_request', message: 'Request parameters are invalid: region must be lowercase letters, digits or hyphens' },
    });
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Add a source' }));
    const form = screen.getByRole('form', { name: 'New S3 source' });
    fireEvent.change(within(form).getByLabelText('Name'), { target: { value: 'Mine' } });
    fireEvent.change(within(form).getByLabelText(/S3 URI/), { target: { value: 's3://mine' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Add source' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Request parameters are invalid: region must be lowercase letters, digits or hyphens'
    );
    // The form stays open to correct the request.
    expect(screen.getByRole('form', { name: 'New S3 source' })).toBeInTheDocument();
  });

  it('removes a source only after confirmation', async () => {
    bridge.remove.mockResolvedValue({ status: 'deleted', deleted: true });
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Remove Team models' }));
    expect(bridge.remove).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Confirm removing Team models' }));
    await waitFor(() => expect(bridge.remove).toHaveBeenCalledWith(SOURCE_ID));
  });

  it('imports with only the hints that were filled and shows an admission refusal', async () => {
    bridge.startImport.mockResolvedValue({
      status: 'rejected',
      error: { code: -32602, class: 'invalid_request', message: 'the keychain holds no credentials for this source' },
    } satisfies S3ImportOutcome);
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Import from Team models' }));
    const form = screen.getByRole('form', { name: 'Import from Team models' });
    fireEvent.change(within(form).getByLabelText(/Family/), { target: { value: 'team' } });
    fireEvent.change(within(form).getByLabelText('Official name'), { target: { value: 'Team Embedder' } });
    fireEvent.change(within(form).getByLabelText(/Model type hint/), { target: { value: 'embedding' } });
    fireEvent.click(within(form).getByRole('button', { name: 'Start import' }));
    await waitFor(() => expect(bridge.startImport).toHaveBeenCalled());
    const request = bridge.startImport.mock.calls[0]?.[0] as Record<string, unknown>;
    expect(request).toEqual({
      operation_id: expect.stringMatching(/^[0-9a-f-]{36}$/) as unknown,
      source_id: SOURCE_ID,
      family: 'team',
      official_name: 'Team Embedder',
      model_type: 'embedding',
    });
    expect('pipeline_tag' in request).toBe(false);
    expect('primary' in request).toBe(false);
    expect(await screen.findByRole('alert')).toHaveTextContent('the keychain holds no credentials for this source');
  });

  it('observes a running import until it completes and refreshes the library', async () => {
    await openPanel();
    // Wait for the loaded source list before freezing timers; the static
    // keychain note openPanel waits for renders before the list resolves.
    await screen.findByRole('button', { name: 'Import from Public models' });
    vi.useFakeTimers();
    bridge.startImport.mockImplementation((request) =>
      Promise.resolve({ status: 'running', operation_id: (request as { operation_id: string }).operation_id, progress: { phase: 'acquiring', downloaded_for_current_file: '2048' } })
    );
    bridge.getImport.mockImplementation((operationId) =>
      Promise.resolve({ status: 'finished', operation_id: operationId, result: { status: 'completed', model_id: 'embedding/team/team-embedder' } })
    );
    fireEvent.click(screen.getByRole('button', { name: 'Import from Public models' }));
    const form = screen.getByRole('form', { name: 'Import from Public models' });
    fireEvent.change(within(form).getByLabelText(/Family/), { target: { value: 'team' } });
    fireEvent.change(within(form).getByLabelText('Official name'), { target: { value: 'Team Embedder' } });
    await act(async () => { fireEvent.click(within(form).getByRole('button', { name: 'Start import' })); });
    expect(screen.getByText(/acquiring: 2.0 KB of the current file/)).toBeInTheDocument();
    expect(bridge.getImport).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(IMPORT_POLL_MS); });
    expect(bridge.getImport).toHaveBeenCalledTimes(1);
    expect(screen.getByText('embedding/team/team-embedder')).toBeInTheDocument();
    expect(onImported).toHaveBeenCalledTimes(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(IMPORT_POLL_MS * 3); });
    expect(bridge.getImport).toHaveBeenCalledTimes(1);
  });

  it('keeps observing after a failed progress read and blocks a second import meanwhile', async () => {
    await openPanel();
    // Wait for the loaded source list before freezing timers; the static
    // keychain note openPanel waits for renders before the list resolves.
    await screen.findByRole('button', { name: 'Import from Public models' });
    vi.useFakeTimers();
    bridge.startImport.mockImplementation((request) =>
      Promise.resolve({ status: 'running', operation_id: (request as { operation_id: string }).operation_id, progress: { phase: 'acquiring', downloaded_for_current_file: '0' } })
    );
    let calls = 0;
    bridge.getImport.mockImplementation((operationId) => {
      calls += 1;
      if (calls === 1) return Promise.reject(new Error('backend busy'));
      return Promise.resolve({ status: 'finished', operation_id: operationId, result: { status: 'completed', model_id: 'embedding/team/second-read' } });
    });
    fireEvent.click(screen.getByRole('button', { name: 'Import from Public models' }));
    const form = screen.getByRole('form', { name: 'Import from Public models' });
    fireEvent.change(within(form).getByLabelText(/Family/), { target: { value: 'team' } });
    fireEvent.change(within(form).getByLabelText('Official name'), { target: { value: 'Team' } });
    await act(async () => { fireEvent.click(within(form).getByRole('button', { name: 'Start import' })); });
    // While it runs, no other import can start.
    expect(screen.getByRole('button', { name: 'Import from Team models' })).toBeDisabled();
    await act(async () => { await vi.advanceTimersByTimeAsync(IMPORT_POLL_MS); });
    expect(screen.getByText(/Progress could not be read: backend busy/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel import' })).toBeInTheDocument();
    await act(async () => { await vi.advanceTimersByTimeAsync(IMPORT_POLL_MS); });
    expect(screen.getByText('embedding/team/second-read')).toBeInTheDocument();
    expect(screen.queryByText(/Progress could not be read/)).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Import from Team models' })).toBeEnabled();
    expect(bridge.startImport).toHaveBeenCalledTimes(1);
  });

  it('stops observing when unmounted', async () => {
    const view = render(<S3SavedSourcesPanel />);
    fireEvent.click(screen.getByRole('button', { name: /Saved S3 sources/ }));
    // Wait for the loaded source list before freezing timers; the static
    // keychain note renders before the list resolves.
    await screen.findByRole('button', { name: 'Import from Public models' });
    vi.useFakeTimers();
    bridge.startImport.mockImplementation((request) =>
      Promise.resolve({ status: 'running', operation_id: (request as { operation_id: string }).operation_id, progress: { phase: 'pending', downloaded_for_current_file: '0' } })
    );
    fireEvent.click(screen.getByRole('button', { name: 'Import from Public models' }));
    const form = screen.getByRole('form', { name: 'Import from Public models' });
    fireEvent.change(within(form).getByLabelText(/Family/), { target: { value: 'f' } });
    fireEvent.change(within(form).getByLabelText('Official name'), { target: { value: 'n' } });
    await act(async () => { fireEvent.click(within(form).getByRole('button', { name: 'Start import' })); });
    view.unmount();
    await act(async () => { await vi.advanceTimersByTimeAsync(IMPORT_POLL_MS * 4); });
    expect(bridge.getImport).not.toHaveBeenCalled();
  });
});
