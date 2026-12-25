import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type {
  ModelPricing,
  RemoteCatalogEntry,
  RemoteProviderView,
  RemoteProvidersOutcome,
} from '@pumas/desktop-contract';
import { CloudPage } from './CloudPage';

const READ_AT = '2026-12-25T10:00:00Z';

function provider(overrides: Partial<RemoteProviderView> = {}): RemoteProviderView {
  return {
    id: 'openrouter',
    display_name: 'OpenRouter',
    description: 'Many providers behind one key.',
    enabled: false,
    notice: {
      version: '1',
      lines: ['Your prompts leave this computer.'],
      terms_url: 'https://provider.example/terms',
      privacy_policy_url: 'https://provider.example/privacy',
      accepted: false,
    },
    credential: { reason: 'No API key is saved.', env: 'OPENROUTER_API_KEY' },
    keys_url: 'https://provider.example/keys',
    base_url: 'https://provider.example',
    default_base_url: 'https://provider.example',
    base_url_editable: false,
    refreshing: false,
    model_count: 0,
    priced_model_count: 0,
    price_source: 'catalog',
    refresh_interval_seconds: 3600,
    default_refresh_interval_seconds: 3600,
    data_controls: [],
    ...overrides,
  };
}

const on = (overrides: Partial<RemoteProviderView> = {}) => provider({
  enabled: true,
  notice: { ...provider().notice, accepted: true },
  credential: { source: 'saved', env: 'OPENROUTER_API_KEY' },
  status: { state: 'reachable', observed_at: READ_AT },
  model_count: 2,
  priced_model_count: 1,
  catalog_observed_at: READ_AT,
  ...overrides,
});

function pricing(overrides: Partial<ModelPricing> = {}): ModelPricing {
  return {
    source: 'catalog',
    currency: 'USD',
    observed_at: READ_AT,
    prices: [
      { unit: 'input_token', per: 1_000_000, amount: '1.25' },
      { unit: 'output_token', per: 1_000_000, amount: '10' },
    ],
    ...overrides,
  };
}

function entry(id: string, overrides: Partial<RemoteCatalogEntry> = {}): RemoteCatalogEntry {
  return { id: `openrouter:${id}`, provider_model_id: id, ...overrides };
}

const priced = (overrides: Partial<ModelPricing> = {}) => entry('lab/priced', {
  name: 'Priced',
  context_length: 128_000,
  pricing: pricing(overrides),
  headline_price: {
    input: { unit: 'input_token', per: 1_000_000, amount: '1.25' },
    output: { unit: 'output_token', per: 1_000_000, amount: '10' },
    varies: false,
  },
});

function install(providers: RemoteProviderView[], models: RemoteCatalogEntry[] = []) {
  let push: ((outcome: RemoteProvidersOutcome) => void) | null = null;
  const api = {
    get_remote_providers: vi.fn(() => Promise.resolve({ success: true, providers })),
    set_remote_provider: vi.fn((): Promise<unknown> => Promise.resolve({ success: true })),
    refresh_remote_catalog: vi.fn(() => Promise.resolve({ success: true })),
    get_remote_catalog: vi.fn((id: string) => Promise.resolve({
      success: true,
      catalog: { provider: id, source: 'https://provider.example/models', observed_at: READ_AT, models },
    })),
    onRemoteProviderUpdate: vi.fn((callback: (outcome: RemoteProvidersOutcome) => void) => {
      push = callback;
      return () => undefined;
    }),
    open_url: vi.fn(() => Promise.resolve({ success: true })),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  return { api, push: (next: RemoteProviderView[]) => act(() => push?.({ success: true, providers: next })) };
}

/** Opens a catalog row, as a click on its summary does in a browser. */
function open(row: HTMLElement) {
  const details = within(row).getByRole('group');
  details.setAttribute('open', '');
  fireEvent(details, new Event('toggle'));
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

describe('CloudPage', () => {
  it('shows what turning a provider on discloses, and asks for no catalog before that', async () => {
    const { api } = install([provider()]);
    render(<CloudPage theme="light" />);
    expect(await screen.findByText('Your prompts leave this computer.')).toBeInTheDocument();
    expect(screen.getByTestId('cloud-state')).toHaveTextContent('Off');
    expect(screen.queryByTestId('cloud-turn-on')).not.toBeInTheDocument();
    expect(api.get_remote_catalog).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('cloud-accept'));
    await waitFor(() => expect(api.set_remote_provider).toHaveBeenCalledWith({
      provider_id: 'openrouter', accept_notice: '1', enabled: true,
    }));
  });

  it('sends the key once, empties the field when it is saved and keeps it when it is refused', async () => {
    const { api } = install([on({ credential: { reason: 'No API key is saved.' } })]);
    api.set_remote_provider.mockResolvedValueOnce({ success: false, reason: 'The keychain is locked.' });
    render(<CloudPage theme="light" />);
    const field = await screen.findByTestId('cloud-key-input');
    expect(field).toHaveAttribute('type', 'password');
    expect(screen.getByTestId('cloud-key-source')).toHaveTextContent('No API key is saved.');
    fireEvent.change(field, { target: { value: ' made-up-key ' } });
    fireEvent.click(screen.getByTestId('cloud-key-save'));
    expect(await screen.findByTestId('cloud-refusal')).toHaveTextContent('The keychain is locked.');
    expect(field).toHaveValue(' made-up-key ');
    fireEvent.click(screen.getByTestId('cloud-key-save'));
    await waitFor(() => expect(field).toHaveValue(''));
    expect(api.set_remote_provider).toHaveBeenLastCalledWith({ provider_id: 'openrouter', api_key: 'made-up-key' });
    expect(screen.queryByTestId('cloud-refusal')).not.toBeInTheDocument();
  });

  it('names the variable a key comes from and offers no way to remove it', async () => {
    install([on({ credential: { source: 'environment', env: 'OPENROUTER_API_KEY' } })]);
    render(<CloudPage theme="light" />);
    expect(await screen.findByTestId('cloud-key-source')).toHaveTextContent('Read from OPENROUTER_API_KEY');
    expect(screen.queryByTestId('cloud-key-remove')).not.toBeInTheDocument();
  });

  it('lists models with the backend’s price, or its reason for having none', async () => {
    install([on()], [priced(), entry('lab/bare', { pricing_reason: 'Its price is per second of audio.' })]);
    render(<CloudPage theme="light" />);
    const rows = await screen.findAllByTestId('cloud-model');
    expect(rows).toHaveLength(2);
    const [first, second] = rows as [HTMLElement, HTMLElement];
    expect(first).toHaveTextContent('Priced');
    expect(first).toHaveTextContent('128,000 tokens');
    expect(within(first).getByTestId('cloud-price')).toHaveTextContent('$1.25 in / $10 out');
    expect(within(first).getByTestId('remote-badge')).toHaveTextContent('OpenRouter');
    expect(within(second).getByTestId('cloud-price')).toHaveTextContent('No price');
    open(second);
    expect(await within(second).findByTestId('cloud-price-reason')).toHaveTextContent('Its price is per second of audio.');
  });

  it('marks prices that could not be read again with their age and why', async () => {
    install([on()], [priced({ stale_reason: 'The price page has no table.' })]);
    render(<CloudPage theme="light" />);
    const row = await screen.findByTestId('cloud-model');
    expect(within(row).getByTestId('cloud-price')).toHaveTextContent(/read .*(ago|yesterday|now)|read in/);
    open(row);
    expect(await within(row).findByTestId('cloud-price-stale')).toHaveTextContent('The price page has no table.');
  });

  it('says a provider is free only when the backend does', async () => {
    install([on({ price_source: 'free' })], [entry('shared', { pricing: pricing({ source: 'free', prices: [] }) })]);
    render(<CloudPage theme="light" />);
    expect(await screen.findByTestId('cloud-price')).toHaveTextContent('Free');
  });

  it('saves the owner’s own price as typed', async () => {
    const { api } = install([on()], [entry('lab/bare')]);
    render(<CloudPage theme="light" />);
    const row = await screen.findByTestId('cloud-model');
    open(row);
    fireEvent.change(await within(row).findByTestId('cloud-own-input'), { target: { value: '0.10' } });
    fireEvent.click(within(row).getByTestId('cloud-own-save'));
    await waitFor(() => expect(api.set_remote_provider).toHaveBeenCalledWith({
      provider_id: 'openrouter',
      owner_prices: { 'lab/bare': { mode: 'fallback', prices: [{ unit: 'input_token', amount: '0.10' }] } },
    }));
    // The saved price is read back, not assumed.
    await waitFor(() => expect(api.get_remote_catalog).toHaveBeenCalledTimes(2));
  });

  it('follows the backend: a rate limit with its time, then a new read of the catalog', async () => {
    const { api, push } = install([on()], [priced()]);
    render(<CloudPage theme="light" />);
    await screen.findByTestId('cloud-model');
    push([on({ status: { state: 'rate_limited', reason: 'OpenRouter asked Pumas to wait.', observed_at: READ_AT, retry_at: '2026-12-25T10:05:00Z' } })]);
    expect(screen.getByTestId('cloud-state')).toHaveTextContent('Asked to wait');
    expect(screen.getByTestId('cloud-state-reason')).toHaveTextContent('OpenRouter asked Pumas to wait.');
    expect(screen.getByTestId('cloud-state-reason')).toHaveTextContent('Try again after');
    await waitFor(() => expect(api.get_remote_catalog).toHaveBeenCalledTimes(2));
  });

  it('finds models by name or id, and draws a long list in parts', async () => {
    const many = Array.from({ length: 150 }, (_, index) => entry(`lab/model-${index}`));
    install([on()], [...many, entry('other/needle')]);
    render(<CloudPage theme="light" />);
    await waitFor(() => expect(screen.getAllByTestId('cloud-model')).toHaveLength(100));
    fireEvent.click(screen.getByRole('button', { name: 'Show more (51 left)' }));
    expect(screen.getAllByTestId('cloud-model')).toHaveLength(151);
    fireEvent.change(screen.getByTestId('cloud-search'), { target: { value: 'NEEDLE' } });
    await waitFor(() => expect(screen.getAllByTestId('cloud-model')).toHaveLength(1));
  });

  it('switches between providers and keeps each one’s own state', async () => {
    install([on(), provider({ id: 'openai', display_name: 'OpenAI', unavailable_reason: 'Its settings could not be read.' })]);
    render(<CloudPage theme="light" />);
    fireEvent.click(await screen.findByTestId('cloud-pick-openai'));
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('OpenAI');
    expect(screen.getByText('Its settings could not be read.')).toBeInTheDocument();
    expect(screen.queryByTestId('cloud-accept')).not.toBeInTheDocument();
  });
});
