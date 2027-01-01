import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ModelInfo } from '../../../types/apps';
import type { FailedUnload, UnloadInProgress } from '../../../types/api-serving';
import type { RequestSchedulerState } from '../../../types/api-access';
import { RequestsPage } from './RequestsPage';

const GIB = 1024 ** 3;
const SETTINGS = { max_wait_seconds: 600, places: 47, keep_free_gpu_bytes: 0, keep_free_system_bytes: 0, unload_all: false, unload_idle_seconds: null, longest_lease_seconds: 900, may_go_ahead: 8, provider_limits: {} };
const RUN = {
  model_id: 'llm/acme/alpha', profile_id: 'router', provider: 'llama_cpp' as const, model_alias: 'quick',
  device_mode: 'auto' as const, context_size: 8192, started_at: '2026-12-29T10:00:00Z', load_ms: 95_000,
};

function off(more: Partial<RequestSchedulerState> = {}): RequestSchedulerState {
  return {
    enabled: false, problem: null, settings: SETTINGS, most_places: 47, keys_that_load: [], interactive_keys: [],
    pinned_models: [], queue: { waiting: [], loading: null, unloading: null, loaded: [], leases: [], changes: [], providers: [] }, model_runs: [], ...more,
  };
}

const busy = off({
  enabled: true,
  queue: {
    loading: { model_id: 'llm/acme/alpha', profile_id: 'router', elapsed_ms: 12_000, usual_ms: 95_000, can_be_stopped: true },
    unloading: null,
    loaded: [
      { model_id: 'llm/acme/beta', profile_id: 'router', by_scheduler: true, requests: 2, idle_ms: 0, kept: 'in_use' },
      { model_id: 'llm/acme/old', profile_id: 'other', by_scheduler: true, requests: 0, idle_ms: 125_000, kept: null },
    ],
    providers: [
      { provider_id: 'openai', running: 4, limit: 4, closed_ms: null },
      { provider_id: 'anthropic', running: 0, limit: null, closed_ms: 40_000 },
    ],
    leases: [{ id: 9, caller: 'owner', app: 'Notes', model_id: 'llm/acme/beta', profile_id: 'router', left_ms: 60_000 }],
    changes: [{ at: '2026-12-29T10:00:00Z', change: 'unloaded', model_id: 'llm/acme/gone', profile_id: 'router', reason: 'it makes room for llm/acme/beta' }],
    waiting: [
      { id: 4, caller: 'owner', app: null, group: null, model_id: 'llm/acme/alpha', profile_id: 'router', waited_ms: 12_000, left_ms: 588_000, priority: 'normal', reason: 'its model is being loaded' },
      { id: 5, caller: 'endpoint_key:k1', app: 'Notes', group: 'Night', model_id: 'llm/acme/gone', profile_id: 'router', waited_ms: 3_000, left_ms: 597_000, priority: 'background', reason: 'llm/acme/alpha is being loaded first' },
    ],
  },
});

const POLICY = {
  keys: [
    { id: 'k1', label: 'Laptop', user: 'Sam', created_at: '2026-12-01T00:00:00Z' },
    { id: 'k2', label: 'Old', created_at: '2026-12-01T00:00:00Z', revoked_at: '2026-12-02T00:00:00Z' },
  ],
  principals: [{ principal: 'owner', name: 'This machine' }],
  grants: [], operations: [], require_endpoint_key: false,
};

const PROVIDERS = [
  { id: 'openai', display_name: 'OpenAI', enabled: true },
  { id: 'anthropic', display_name: 'Anthropic', enabled: true },
  { id: 'google-gemini', display_name: 'Google Gemini', enabled: false },
];

function open(scheduler: RequestSchedulerState, next = scheduler, reason: string | null = null, unloads: UnloadInProgress[] = [], failedUnloads: FailedUnload[] = []) {
  const answer = vi.fn(() => Promise.resolve({ success: reason === null, reason, scheduler: next }));
  const api = {
    get_request_scheduler: vi.fn(() => Promise.resolve({ success: true, reason: null, scheduler })),
    set_request_scheduler: answer,
    set_key_may_load: vi.fn(answer),
    set_key_may_be_interactive: vi.fn(answer),
    cancel_waiting_request: vi.fn(answer),
    forget_model_run: vi.fn(answer),
    unserve_model: vi.fn(() => Promise.resolve({ success: true, unloaded: reason === null, error: reason })),
    set_model_pinned: vi.fn(answer),
    end_model_lease: vi.fn(answer),
    get_access_policy: vi.fn(() => Promise.resolve(POLICY)),
    get_remote_providers: vi.fn(() => Promise.resolve({ success: true, reason: null, providers: PROVIDERS })),
    onRemoteProviderUpdate: vi.fn(() => () => undefined),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  const models = [{ id: 'llm/acme/alpha', name: 'Alpha' }, { id: 'llm/acme/beta', name: 'Beta' }] as unknown as ModelInfo[];
  render(<RequestsPage libraryModels={models} unloads={unloads} failedUnloads={failedUnloads} />);
  return { api, user: userEvent.setup() };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

const onSwitch = () => screen.findByRole('switch', { name: /Load models on demand/ });

describe('RequestsPage', () => {
  it('stops a load that takes too long, and says when it was not stopped', async () => {
    const { api, user } = open(busy, busy, 'the router does not answer');
    await user.click(await screen.findByRole('button', { name: 'Stop loading Alpha' }));
    expect(api.unserve_model).toHaveBeenCalledWith({ model_id: 'llm/acme/alpha', profile_id: 'router' });
    expect(await screen.findByRole('alert')).toHaveTextContent('the router does not answer');
  });

  it('says what turning it on does, and shows no queue while it is off', async () => {
    const { api, user } = open(off(), off({ enabled: true }));
    const toggle = await onSwitch();
    expect(toggle).toHaveAttribute('aria-checked', 'false');
    expect(screen.getByText(/^A request for a model that is not loaded waits while Pumas loads it, instead of being refused/)).toBeInTheDocument();
    expect(screen.queryByTestId('requests-queue')).not.toBeInTheDocument();
    api.get_request_scheduler.mockResolvedValue({ success: true, reason: null, scheduler: off({ enabled: true }) });
    await user.click(toggle);
    expect(api.set_request_scheduler).toHaveBeenCalledWith({ enabled: true });
    expect(await screen.findByText('Nothing is loaded and nothing waits.')).toBeInTheDocument();
    expect(toggle).toHaveAttribute('aria-checked', 'true');
  });

  it('shows what loads, runs and waits, and cancels a wait', async () => {
    const { api, user } = open(busy);
    const loading = await screen.findByRole('listitem', { name: 'Loading Alpha' });
    expect(loading).toHaveTextContent('took 1 min 35 s the last time');
    expect(loading).toHaveTextContent('12 s');
    expect(screen.getByRole('listitem', { name: 'Beta is loaded' })).toHaveTextContent('In use2 requests');
    expect(screen.getByRole('listitem', { name: 'llm/acme/old is loaded' })).toHaveTextContent('Not used for 2 min 5 s');
    // A model that is not in the library shows by its id.
    const waiting = await screen.findByRole('listitem', { name: 'Laptop waits for llm/acme/gone' });
    expect(waiting).toHaveTextContent('Laptop · Notes · Night · lets others go first · Alpha is being loaded first');
    await user.click(within(waiting).getByRole('button', { name: 'Cancel the request of Laptop' }));
    expect(api.cancel_waiting_request).toHaveBeenCalledWith(5);
  });

  it('lets a key have models loaded, and leaves out revoked ones', async () => {
    const { api, user } = open(off({ enabled: true }));
    const load = within(await screen.findByTestId('requests-keys'));
    expect(screen.queryByRole('switch', { name: /Old/ })).not.toBeInTheDocument();
    await user.click(load.getByRole('switch', { name: /Laptop/ }));
    expect(api.set_key_may_load).toHaveBeenCalledWith('k1', true);
    await user.click(within(screen.getByTestId('requests-first')).getByRole('switch', { name: /Laptop/ }));
    expect(api.set_key_may_be_interactive).toHaveBeenCalledWith('k1', true);
  });

  it('saves all limits together, and shows the reason when they are refused', async () => {
    const { api, user } = open(off({ enabled: true }), off({ enabled: true }), 'from 1 to 47 requests can be allowed to wait');
    const wait = await screen.findByRole('spinbutton', { name: 'Longest wait (minutes)' });
    expect(wait).toHaveValue(10);
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
    await user.clear(wait);
    await user.type(wait, '2.5');
    const gpu = screen.getByRole('spinbutton', { name: 'Keep free on the GPU (GB)' });
    await user.clear(gpu);
    await user.type(gpu, '4');
    await user.type(screen.getByRole('spinbutton', { name: 'Unload when not used for (minutes)' }), '30');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(api.set_request_scheduler).toHaveBeenCalledWith({
      settings: { max_wait_seconds: 150, places: 47, keep_free_gpu_bytes: 4 * GIB, keep_free_system_bytes: 0, unload_all: false, unload_idle_seconds: 1800, longest_lease_seconds: 900, may_go_ahead: 8, provider_limits: {} },
    });
    expect(await screen.findByTestId('requests-refusal')).toHaveTextContent('from 1 to 47');
    expect(wait).toHaveValue(2.5);
  });

  it('shows at most two decimals, and keeps what nobody changed exactly', async () => {
    const settings = { ...SETTINGS, max_wait_seconds: 20, unload_idle_seconds: 100, longest_lease_seconds: 1000, keep_free_gpu_bytes: 1_234_567_890 };
    const { api, user } = open(off({ enabled: true, settings }));
    expect(await screen.findByRole('spinbutton', { name: 'Longest wait (minutes)' })).toHaveValue(0.33);
    expect(screen.getByRole('spinbutton', { name: 'Unload when not used for (minutes)' })).toHaveValue(1.67);
    expect(screen.getByRole('spinbutton', { name: 'An app can keep a model for (minutes)' })).toHaveValue(16.67);
    expect(screen.getByRole('spinbutton', { name: 'Keep free on the GPU (GB)' })).toHaveValue(1.15);
    const places = screen.getByRole('spinbutton', { name: 'Requests that may wait' });
    await user.clear(places);
    await user.type(places, '9');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(api.set_request_scheduler).toHaveBeenCalledWith({ settings: { ...settings, places: 9 } });
  });

  it('keeps a model loaded, ends a lease, and says what was unloaded', async () => {
    const { api, user } = open(busy);
    await user.click(await screen.findByRole('button', { name: 'Keep Beta loaded' }));
    expect(api.set_model_pinned).toHaveBeenCalledWith('llm/acme/beta', true);
    await user.click(screen.getByRole('button', { name: 'Stop Notes from keeping Beta loaded' }));
    expect(api.end_model_lease).toHaveBeenCalledWith(9);
    await user.click(screen.getByText(/What Pumas loaded and unloaded/));
    expect(screen.getByText('Unloaded llm/acme/gone')).toBeInTheDocument();
    expect(screen.getByText('it makes room for Beta')).toBeInTheDocument();
  });

  it('unloads the models of the owner only when that is turned on, and unpins one that is not loaded', async () => {
    const { api, user } = open(off({ enabled: true, pinned_models: ['llm/acme/alpha'] }));
    await user.click(await screen.findByRole('switch', { name: /Also unload models you started/ }));
    expect(api.set_request_scheduler).toHaveBeenCalledWith({ settings: { ...SETTINGS, unload_all: true } });
    await user.click(screen.getByRole('button', { name: 'Let Alpha be unloaded' }));
    expect(api.set_model_pinned).toHaveBeenCalledWith('llm/acme/alpha', false);
  });

  it('shows a model as loaded on one profile while it is unloaded on the other', async () => {
    const queue = {
      ...busy.queue,
      loaded: busy.queue.loaded.slice(0, 1).flatMap((beta) => [beta, { ...beta, profile_id: 'second' }]),
      unloading: { model_id: 'llm/acme/beta', profile_id: 'second', elapsed_ms: 1_000, reason: 'it makes room for llm/acme/alpha' },
    };
    open({ ...busy, queue });
    expect(await screen.findByRole('listitem', { name: 'Unloading Beta' })).toBeInTheDocument();
    expect(screen.getAllByRole('listitem', { name: 'Beta is loaded' })).toHaveLength(1);
  });

  it('says why a model stayed that the owner stopped, also with the scheduler off', async () => {
    open(off(), undefined, null, [], [{
      model_id: 'llm/acme/alpha', profile_id: 'router', failed_at: '', reason: 'the runtime does not react', force_also_stops: ['llm/acme/beta'],
    }]);
    const row = await screen.findByRole('listitem', { name: 'Could not unload Alpha' });
    expect(row).toHaveTextContent('Could not unload it: the runtime does not react');
    fireEvent.click(screen.getByRole('button', { name: 'Force stop Alpha' }));
    expect(row).toHaveTextContent('Beta runs in the same engine and can stop too.');
  });

  it('shows a model that the owner stopped, and can force it', async () => {
    const queue = { ...busy.queue, loaded: busy.queue.loaded.slice(0, 1) };
    const [model_id, profile_id] = queue.loaded.flatMap((beta) => [beta.model_id, beta.profile_id]) as [string, string];
    const { api, user } = open({ ...busy, queue }, undefined, null, [
      { model_id, profile_id, started_at: '', waits_for: 1, forced: false },
    ]);
    expect(await screen.findByRole('listitem', { name: 'Unloading Beta' })).toHaveTextContent('waiting for 1 response');
    expect(screen.queryByRole('listitem', { name: 'Beta is loaded' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Force stop Beta' }));
    expect(api.unserve_model).toHaveBeenCalledWith({ model_id, profile_id, force: true });
  });

  it('shows what runs at cloud providers, and limits one', async () => {
    const { api, user } = open(busy);
    expect(await screen.findByRole('listitem', { name: 'Requests at OpenAI' })).toHaveTextContent('at most 4 at once4 requests');
    expect(screen.getByRole('listitem', { name: 'Requests at Anthropic' })).toHaveTextContent('Asked for a pause, 40 s left');
    const form = within(await screen.findByRole('form', { name: 'Cloud providers' }));
    expect(form.queryByRole('spinbutton', { name: 'Google Gemini' })).not.toBeInTheDocument();
    await user.type(form.getByRole('spinbutton', { name: 'OpenAI' }), '3');
    await user.click(form.getByRole('button', { name: 'Save' }));
    expect(api.set_request_scheduler).toHaveBeenCalledWith({ settings: { ...SETTINGS, provider_limits: { openai: 3 } } });
  });

  it('lists the settings models last ran with, and forgets them', async () => {
    const { api, user } = open(off({ model_runs: [RUN] }));
    await user.click(await screen.findByText(/Settings that models last ran with/));
    const run = screen.getByRole('listitem', { name: 'Alpha' });
    expect(run).toHaveTextContent('as quick · router · 8K context · loaded in 1 min 35 s');
    await user.click(within(run).getByRole('button', { name: 'Forget the settings of Alpha' }));
    expect(api.forget_model_run).toHaveBeenCalledWith('llm/acme/alpha', 'router');
  });

  it('shows why it cannot work, and why there is no answer', async () => {
    const { api } = open(off({ enabled: true, problem: 'the usage ledger cannot be used' }));
    expect(await screen.findByTestId('requests-problem')).toHaveTextContent('the usage ledger cannot be used');
    api.get_request_scheduler.mockRejectedValue(new Error('the backend is gone'));
    await waitFor(() => expect(api.get_request_scheduler.mock.calls.length).toBeGreaterThan(1), { timeout: 3000 });
    expect(await onSwitch()).toHaveAttribute('aria-checked', 'true');
  });
});
