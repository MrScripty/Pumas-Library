import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { HfSearchOptions, SearchHFModelsResponse } from '../types/api-models';
import type { RemoteModelInfo } from '../types/apps';
import { APIError } from '../errors';
import { ModelManager } from './ModelManager';
const mocks = vi.hoisted(() => ({ search: vi.fn(), details: vi.fn(), start: vi.fn() }));
vi.mock('../api/adapter', () => ({ api: { search_hf_models: mocks.search, get_hf_download_details: mocks.details }, isAPIAvailable: () => true }));
vi.mock('../hooks/useDownloadCompletionRefresh', () => ({
  useDownloadCompletionRefresh: vi.fn(),
}));

vi.mock('../hooks/useExistingLibraryChooser', () => ({
  useExistingLibraryChooser: () => ({
    chooseExistingLibrary: vi.fn(),
    isChoosingExistingLibrary: false,
  }),
}));

vi.mock('../hooks/useHfAuthPrompt', () => ({
  useHfAuthPrompt: () => ({
    closeHfAuth: vi.fn(),
    isHfAuthOpen: false,
    openHfAuth: vi.fn(),
  }),
}));

vi.mock('../hooks/useModelDownloads', () => ({
  useModelDownloads: () => ({
    cancelDownload: vi.fn(),
    downloadErrors: {},
    downloadStatusByRepo: {},
    hasActiveDownloads: false,
    pauseDownload: vi.fn(),
    resumeDownload: vi.fn(),
    setDownloadErrors: vi.fn(),
    startDownload: mocks.start,
  }),
}));

vi.mock('../hooks/useModelImportPicker', () => ({
  useModelImportPicker: () => ({
    closeImportDialog: vi.fn(),
    completeImport: vi.fn(),
    importPaths: [],
    openImportPicker: vi.fn(),
    pickerError: null,
    isPicking: false,
    showImportDialog: false,
  }),
}));

vi.mock('../hooks/useModelLibraryActions', () => ({
  useModelLibraryActions: () => ({
    expandedRelated: new Set<string>(),
    handleDeleteModel: vi.fn(),
    handleRecoverPartialDownload: vi.fn(),
    handleToggleRelated: vi.fn(),
    openRemoteUrl: vi.fn(),
    recoveringPartialModelIds: new Set<string>(),
    recoveryRefusals: {},
    clearRecoveryRefusal: () => undefined,
    relatedModelsById: {},
  }),
}));


vi.mock('../hooks/useNetworkStatus', () => ({
  useNetworkStatus: () => ({
    circuitBreakerRejections: 0,
    isOffline: true,
    isRateLimited: false,
    successRate: 1,
  }),
}));


vi.mock('./HuggingFaceAuthDialog', () => ({
  HuggingFaceAuthDialog: () => null,
}));

vi.mock('./LinkHealthStatus', () => ({
  LinkHealthStatus: () => null,
}));

vi.mock('./MigrationReportsPanel', () => ({
  MigrationReportsPanel: () => null,
}));

vi.mock('./ModelImportDialog', () => ({
  ModelImportDialog: () => null,
}));



vi.mock('./LocalModelsList', () => ({ LocalModelsList: () => null }));
const base = process.env['PUMAS_HF_UI_RPC_URL'];
function fixture(name: string, owner = 'acme', discovery: Record<string, unknown> = {}): RemoteModelInfo {
  const repoId = `${owner}/${name}`;
  return { repoId, name, developer: owner, kind: 'text-generation', formats: ['gguf'], quants: ['Q4_K_M'], url: `https://huggingface.co/${repoId}`, downloads: 1, compatibleEngines: [], downloadOptions: [], modelCard: { pumas_discovery: { source: 'anonymous-hf-detail-cache', seen_with: 'anonymous', discovery_only: true, visibility_observed: 'public-ungated', source_url: `https://huggingface.co/api/models/${repoId}`, observed_at: '2026-01-01T00:00:00Z', fresh_until: '2026-01-01T01:00:00Z', freshness: 'stale', revision_observed: name === 'NoRevision' ? null : name === 'Beta' ? 'b'.repeat(40) : 'a'.repeat(40), ...discovery } } };
}
// Mirrors the qualification seed: anonymous details, nonpublic details and one search-cache row.
const cachedFixtures = () => [
  fixture('Alpha'), fixture('Beta'), fixture('NoRevision'),
  fixture('OnlineFixture', 'acme', { source: 'hf-search-cache', seen_with: null, visibility_observed: 'unknown', revision_observed: null }),
  fixture('Hidden', 'gated', { visibility_observed: 'gated' }),
  fixture('Hidden', 'private', { visibility_observed: 'private' }),
  fixture('Hidden', 'unknown', { visibility_observed: 'unknown' }),
];
async function search(query: string, kind: string | null, limit: number, hydrateLimit: number, refresh?: boolean, options?: HfSearchOptions) {
  if (base) {
    const response = await fetch(`${base}/rpc`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, signal: AbortSignal.timeout(5000), body: JSON.stringify({ jsonrpc: '2.0', id: 321, method: 'search_hf_models', params: { query, kind, limit, hydrate_limit: hydrateLimit, refresh, ...options } }) });
    const body = await response.json() as { error?: unknown; id: number; result: SearchHFModelsResponse };
    if (body.error || body.id !== 321) throw new APIError('Actual RPC envelope failed', 'search_hf_models');
    return body.result;
  }
  if (query.startsWith('cache:')) {
    const tokens = query.slice(6).trim().toLowerCase().split(/\s+/).filter(Boolean);
    return { success: true, models: cachedFixtures().filter(m => tokens.every(token => `${m.repoId} ${m.name === 'OnlineFixture' ? '' : 'multilingual'}`.toLowerCase().includes(token))) };
  }
  return query === 'online-fixture' ? { success: true, models: [{ ...fixture('OnlineFixture'), totalSizeBytes: 1048576 }] }
    : { success: true, models: [], answered_from: 'catalog', ...(options?.local === 'only' ? {} : { notice: { code: 'offline', message: 'Hugging Face could not be reached. Showing only models Pumas has seen before.' } }) };
}
function mount() {
  render(<ModelManager mode="discover" searchQuery="" filter="all" onFilterChange={vi.fn()} onShowDiscover={vi.fn()} onShowMaintenance={vi.fn()} onShowLibrary={vi.fn()} engineInfo={(provider) => ({ name: provider, iconSrc: "" })} modelGroups={[]} libraryLoadStatus="ready" starredModels={new Set()} excludedModels={new Set()} selectedAppId={null} onToggleStar={vi.fn()} onToggleLink={vi.fn()} onAddModels={vi.fn()} />);
  fireEvent.click(screen.getByRole('button', { name: 'Saved details (offline)' }));
}
function query(value: string) { fireEvent.change(screen.getByRole('searchbox'), { target: { value } }); }
/**
 * Starts the search that waits for typing to pause, and lets its answer render.
 * The pause runs on the test's clock and the answer is awaited itself, so a busy
 * machine only makes this slower.
 */
async function answered() {
  await act(async () => { await vi.runOnlyPendingTimersAsync(); await mocks.search.mock.results.at(-1)?.value; });
}
describe('mounted cached discovery workflow (actual loopback RPC when configured)', () => {
  beforeEach(() => { vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] }); mocks.search.mockReset().mockImplementation(search); mocks.details.mockReset(); mocks.start.mockReset(); });
  afterEach(() => { cleanup(); vi.useRealTimers(); });
  it('shows saved provenance, labels nonpublic and search-cache rows and never offers new downloads', async () => {
    mount(); await answered(); expect(screen.getByText('Beta')).toBeInTheDocument();
    expect(screen.getAllByText('Hidden')).toHaveLength(3);
    expect(screen.getByText('Access when observed: private')).toBeInTheDocument();
    expect(screen.getByText('Access when observed: gated')).toBeInTheDocument();
    expect(screen.getByText('Source: https://huggingface.co/api/models/acme/OnlineFixture')).toBeInTheDocument();
    expect(screen.getByText('Seen: not recorded')).toBeInTheDocument();
    expect(screen.getAllByText(/^Cached observation/).length).toBeGreaterThan(0);
    expect(screen.getByText('Source: https://huggingface.co/api/models/acme/Beta')).toBeInTheDocument();
    expect(screen.getByText('b'.repeat(40))).toBeInTheDocument();
    expect(screen.getAllByText('Not recorded')).toHaveLength(2);
    expect(screen.queryByRole('button', { name: /download options|load details|all files/i })).not.toBeInTheDocument();
    expect(screen.getAllByText(/Switch to Hugging Face search for current download details/)).toHaveLength(7);
    expect(mocks.search).toHaveBeenCalledWith('cache:', null, 25, 0);
    expect(mocks.details).not.toHaveBeenCalled(); expect(mocks.start).not.toHaveBeenCalled();
  });
  it('narrows the saved rows to a query and drops them for a Hugging Face search', async () => {
    mount(); query('Beta multilingual'); await answered();
    expect(screen.getAllByLabelText('Cached discovery observation')).toHaveLength(1);
    expect(screen.getByText('Beta')).toBeInTheDocument();
    expect(screen.getByText(/^Observed:/).querySelector('time')).toHaveAttribute('datetime');
    query('online-fixture'); fireEvent.click(screen.getByRole('button', { name: 'Hugging Face' }));
    expect(screen.queryByLabelText('Cached discovery observation')).not.toBeInTheDocument();
    await answered(); expect(screen.getByText('OnlineFixture')).toBeInTheDocument();
    expect(screen.queryByLabelText('Cached discovery observation')).not.toBeInTheDocument();
    expect(mocks.search).toHaveBeenLastCalledWith('online-fixture', null, 25, 0, false, expect.objectContaining({ local: 'include' }));
  });
  it('cancels queued queries and ignores a cached reply delivered after source switching', async () => {
    let deliver!: () => void; const held = new Promise<void>(resolve => { deliver = resolve; });
    let entered!: () => void; const fetched = new Promise<void>(resolve => { entered = resolve; });
    mocks.search.mockImplementation(async (...args: Parameters<typeof search>) => { const response = await search(...args); if (args[0] === 'cache:Beta') { entered(); await held; } return response; });
    mount(); query('will-be-cancelled'); query('Beta');
    await act(async () => { await vi.runOnlyPendingTimersAsync(); await fetched; });
    expect(mocks.search.mock.calls.some(call => call[0] === 'cache:will-be-cancelled')).toBe(false);
    query('online-fixture'); fireEvent.click(screen.getByRole('button', { name: 'Hugging Face' }));
    await answered(); expect(screen.getByText('OnlineFixture')).toBeInTheDocument();
    await act(async () => { deliver(); await held; });
    expect(screen.queryByText('Beta')).not.toBeInTheDocument();
    expect(screen.queryByLabelText('Cached discovery observation')).not.toBeInTheDocument();
    expect(mocks.details).not.toHaveBeenCalled(); expect(mocks.start).not.toHaveBeenCalled();
  });
  it('says why ordinary search shows only saved models, and still offers the offline view', async () => {
    mount(); await answered(); expect(screen.getByText('Beta')).toBeInTheDocument();
    query('owned-upstream-unavailable'); fireEvent.click(screen.getByRole('button', { name: 'Hugging Face' }));
    await answered(); expect(screen.getByText(/Hugging Face could not be reached/)).toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByText('No saved models match your search.')).toBeInTheDocument();
    expect(screen.queryByText('Beta')).not.toBeInTheDocument();
    query('Beta'); fireEvent.click(screen.getByRole('button', { name: 'Saved details (offline)' }));
    await answered(); expect(screen.getByText('Beta')).toBeInTheDocument(); expect(screen.getByText(/^Cached observation/)).toBeInTheDocument();
  });
});
