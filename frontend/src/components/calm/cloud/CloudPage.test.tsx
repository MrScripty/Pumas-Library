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
    currency: 'USD',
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
  credential: { source: 'saved', saved_for: 'https://provider.example', env: 'OPENROUTER_API_KEY' },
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
  return { id: `openrouter:${id}`, provider_model_id: id, free: false, ...overrides };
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
    get_access_policy: vi.fn(() => Promise.resolve({ success: true, principals: [], keys: [], operations: [], require_endpoint_key: false,
      grants: [{ id: 'g0', principal: 'owner', selector: { kind: 'all_local' }, built_in: true }] })),
    set_access_grant: vi.fn(() => Promise.resolve({ success: true })),
    get_budgets: vi.fn(() => Promise.resolve({ success: true, budgets: [] })),
    get_model_capabilities: vi.fn((): Promise<unknown> => Promise.resolve({
      contract_version: 1, request_id: null,
      error: { code: 'access_denied', message: 'You have not allowed yourself to use this model.' },
    })),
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
    expect(within(screen.getByTestId('cloud-key')).getByRole('status')).toHaveTextContent('Saved.');
    fireEvent.change(field, { target: { value: 'next' } });
    expect(within(screen.getByTestId('cloud-key')).getByRole('status')).toBeEmptyDOMElement();
  });

  it('keeps a refusal that arrives after the owner moved to another provider', async () => {
    const { api } = install([on(), provider({ id: 'openai', display_name: 'OpenAI' })]);
    let refuse: (outcome: unknown) => void = () => undefined;
    api.set_remote_provider.mockReturnValue(new Promise((resolve) => { refuse = resolve; }));
    render(<CloudPage theme="light" />);
    fireEvent.click(await screen.findByTestId('cloud-key-remove'));
    fireEvent.click(screen.getByTestId('cloud-pick-openai'));
    await act(async () => refuse({ success: false, reason: 'The keychain is locked.' }));
    expect(screen.queryByTestId('cloud-refusal')).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('cloud-pick-openrouter'));
    expect(within(screen.getByTestId('cloud-key')).getByTestId('cloud-refusal')).toHaveTextContent('The keychain is locked.');
  });

  it('shows no read failure for a provider that is off', async () => {
    const failure = { at: READ_AT, reason: 'Not read.' };
    install([provider({ catalog_failure: failure, pricing_failure: failure })]);
    render(<CloudPage theme="light" />);
    await screen.findByTestId('cloud-notice');
    expect(screen.queryByText(/Not read\./)).not.toBeInTheDocument();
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
    expect(within(row).getByTestId('cloud-price')).toHaveTextContent(/old, read /);
    open(row);
    expect(await within(row).findByTestId('cloud-price-stale')).toHaveTextContent('The price page has no table.');
  });

  it('says a provider is free only when the backend does', async () => {
    install([on({ price_source: 'free' })], [entry('shared', { free: true, pricing: pricing({ source: 'free', prices: [] }) })]);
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

  it('finds a free language model: filters, sorts and counts', async () => {
    const zero = { input: { unit: 'input_token' as const, per: 1_000_000, amount: '0' }, output: { unit: 'output_token' as const, per: 1_000_000, amount: '0' }, varies: false };
    const text = { input_modalities: ['text' as const], output_modalities: ['text' as const] };
    install([on()], [
      { ...priced(), ...text },
      entry('lab/cheap', { ...text, pricing: pricing(), headline_price: { ...zero, input: { ...zero.input, amount: '0.2' }, output: { ...zero.output, amount: '0.4' } } }),
      entry('lab/draws', { input_modalities: ['text'], output_modalities: ['image'], free: true, pricing: pricing(), headline_price: zero }),
      entry('lab/free', { ...text, free: true, pricing: pricing(), headline_price: zero }),
    ]);
    render(<CloudPage theme="light" />);
    const names = () => screen.getAllByTestId('cloud-model').map((row) => row.querySelector('.n1')?.textContent);
    await screen.findAllByTestId('cloud-model');
    expect(screen.getByTestId('cloud-count')).toHaveTextContent(/^4 models$/);
    fireEvent.change(screen.getByRole('combobox', { name: 'Sort by' }), { target: { value: 'input' } });
    await waitFor(() => expect(names()).toEqual(['lab/draws', 'lab/free', 'lab/cheap', 'Priced']));
    fireEvent.change(screen.getByRole('combobox', { name: 'Makes' }), { target: { value: 'text' } });
    await waitFor(() => expect(names()).toEqual(['lab/free', 'lab/cheap', 'Priced']));
    fireEvent.click(screen.getByRole('button', { name: 'Free' }));
    await waitFor(() => expect(names()).toEqual(['lab/free']));
    expect(screen.getByRole('button', { name: 'Free' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('cloud-price')).toHaveTextContent('Free');
    expect(screen.getByTestId('cloud-count')).toHaveTextContent('1 of 4 models');
    // Every model takes text, so there is nothing to choose.
    expect(screen.queryByTestId('cloud-takes')).not.toBeInTheDocument();
  });

  it('offers no filter for what a provider does not say', async () => {
    install([on()], [entry('lab/one'), entry('lab/two')]);
    render(<CloudPage theme="light" />);
    await screen.findAllByTestId('cloud-model');
    for (const id of ['cloud-free', 'cloud-takes', 'cloud-makes', 'cloud-sort']) {
      expect(screen.queryByTestId(id)).not.toBeInTheDocument();
    }
  });

  it('shows a refusal beside the form that was refused', async () => {
    const { api } = install([on()], [entry('lab/bare')]);
    api.set_remote_provider.mockResolvedValue({ success: false, reason: 'That is not an amount.' });
    render(<CloudPage theme="light" />);
    const row = await screen.findByTestId('cloud-model');
    open(row);
    fireEvent.change(await within(row).findByTestId('cloud-own-input'), { target: { value: 'much' } });
    fireEvent.click(within(row).getByTestId('cloud-own-save'));
    expect(await within(row).findByRole('alert')).toHaveTextContent('That is not an amount.');
    fireEvent.click(screen.getByTestId('cloud-interval-save'));
    expect(await within(screen.getByTestId('cloud-settings')).findByRole('alert')).toBeInTheDocument();
  });

  it('stays on a provider that is turned off', async () => {
    const others = provider({ id: 'openai', display_name: 'OpenAI' });
    const { push } = install([others, on()]);
    render(<CloudPage theme="light" />);
    expect(await screen.findByRole('heading', { level: 1 })).toHaveTextContent('OpenRouter');
    fireEvent.change(screen.getByTestId('cloud-key-input'), { target: { value: 'half a k' } });
    push([{ ...others, enabled: true, status: { state: 'reachable', observed_at: READ_AT } }, provider()]);
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('OpenRouter');
    expect(screen.getByTestId('cloud-key-input')).toHaveValue('half a k');
  });

  it('marks the owner’s price and shows what it replaces', async () => {
    const own = pricing({ source: 'owner', prices: [{ unit: 'input_token', per: 1_000_000, amount: '9' }] });
    const headline_price = { input: { unit: 'input_token' as const, per: 1_000_000, amount: '9' }, varies: false };
    install([on()], [
      entry('lab/override', { pricing: own, headline_price, provider_pricing: pricing() }),
      entry('lab/fallback', { pricing: own, headline_price, pricing_reason: 'Its price is per song.' }),
    ]);
    render(<CloudPage theme="light" />);
    const [replaced, missing] = await screen.findAllByTestId('cloud-model') as [HTMLElement, HTMLElement];
    expect(within(replaced).getByTestId('cloud-price')).toHaveTextContent('$9 in');
    expect(within(replaced).getByTestId('cloud-price')).toHaveTextContent('your price');
    open(replaced);
    expect(await within(replaced).findByTestId('cloud-provider-pricing')).toHaveTextContent('$1.25 per 1,000,000 input tokens');
    open(missing);
    expect(await within(missing).findByTestId('cloud-price-reason')).toHaveTextContent('Its price is per song.');
  });

  it('says when a price or the list was read only in part', async () => {
    install(
      [on({ catalog_failure: { reason: '2 entries have no id.', at: READ_AT } })],
      [priced({ unread: ['the output price'] })],
    );
    render(<CloudPage theme="light" />);
    expect(await screen.findByTestId('cloud-price')).toHaveTextContent('partly read');
    expect(screen.getByTestId('cloud-catalog-failure')).toHaveTextContent('2 entries have no id.');
  });

  it('lets the owner turn a provider off while a refresh runs', async () => {
    const { api } = install([on()]);
    api.refresh_remote_catalog.mockReturnValue(new Promise(() => undefined));
    render(<CloudPage theme="light" />);
    fireEvent.click(await screen.findByTestId('cloud-refresh'));
    expect(screen.getByTestId('cloud-refresh')).toBeDisabled();
    expect(screen.getByTestId('cloud-turn-off')).toBeEnabled();
    fireEvent.click(screen.getByTestId('cloud-turn-off'));
    await waitFor(() => expect(api.set_remote_provider).toHaveBeenCalledWith({ provider_id: 'openrouter', enabled: false }));
  });

  it('keeps the owner’s prices the form has no field for, and empties it after Remove', async () => {
    const saved = {
      mode: 'override' as const,
      entered_at: READ_AT,
      prices: [
        { unit: 'input_token' as const, per: 1_000_000, amount: '1' },
        { unit: 'request' as const, per: 1, amount: '0.5' },
      ],
    };
    const { api } = install([on()], [entry('lab/own', { owner_price: saved })]);
    render(<CloudPage theme="light" />);
    const row = await screen.findByTestId('cloud-model');
    open(row);
    fireEvent.change(await within(row).findByTestId('cloud-own-input'), { target: { value: '2' } });
    fireEvent.click(within(row).getByTestId('cloud-own-save'));
    await waitFor(() => expect(api.set_remote_provider).toHaveBeenCalledWith({
      provider_id: 'openrouter',
      owner_prices: { 'lab/own': { mode: 'override', prices: [{ unit: 'input_token', amount: '2' }, { unit: 'request', amount: '0.5' }] } },
    }));
    await waitFor(() => expect(within(row).getByTestId('cloud-own-remove')).toBeEnabled());
    fireEvent.click(within(row).getByTestId('cloud-own-remove'));
    await waitFor(() => expect(within(row).getByTestId('cloud-own-input')).toHaveValue(''));
    expect(within(row).getByTestId('cloud-saved')).toHaveTextContent('Removed.');
  });

  it('offers to remove a saved key that is not in use', async () => {
    install([on({ credential: { saved_for: 'https://old.example', reason: 'The saved key was entered for another address.' } })]);
    render(<CloudPage theme="light" />);
    expect(await screen.findByTestId('cloud-key-remove')).toBeInTheDocument();
  });

  it('shows a load failure without claiming there are no providers', async () => {
    const { api } = install([]);
    api.get_remote_providers.mockRejectedValue(new Error('The backend is not running.'));
    render(<CloudPage theme="light" />);
    expect(await screen.findByRole('alert')).toHaveTextContent('The backend is not running.');
    expect(screen.queryByText(/No cloud providers/)).not.toBeInTheDocument();
  });

  it('switches between providers and keeps each one’s own state', async () => {
    install([on(), provider({ id: 'openai', display_name: 'OpenAI', unavailable_reason: 'Its settings could not be read.' })]);
    render(<CloudPage theme="light" />);
    fireEvent.click(await screen.findByTestId('cloud-pick-openai'));
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('OpenAI');
    expect(screen.getByText('Its settings could not be read.')).toBeInTheDocument();
    expect(screen.queryByTestId('cloud-accept')).not.toBeInTheDocument();
  });

  it('lets the owner use the provider’s models, and is off until then', async () => {
    const { api } = install([on()], [priced()]);
    render(<CloudPage theme="dark" />);
    const toggle = await screen.findByRole('switch', { name: /^Use its models here/ });
    await waitFor(() => expect(toggle).toBeEnabled());
    expect(toggle).toHaveAttribute('aria-checked', 'false');
    expect(toggle).toHaveAccessibleName(/apps on this machine that send no key\. OpenRouter bills your account/);
    fireEvent.click(toggle);
    await waitFor(() => expect(api.set_access_grant).toHaveBeenCalledWith({
      principal: 'owner', selector: { kind: 'provider', provider: 'openrouter' }, operations: null,
    }));
  });

  it('tries a model in its own row, or says why it cannot be used', async () => {
    const { api } = install([on()], [priced()]);
    render(<CloudPage theme="dark" />);
    const row = await screen.findByTestId('cloud-model');
    expect(api.get_model_capabilities).not.toHaveBeenCalled();
    open(row);
    expect(await within(row).findByText('You have not allowed yourself to use this model.')).toBeInTheDocument();
    expect(api.get_model_capabilities).toHaveBeenCalledWith('openrouter:lab/priced', 'openrouter');
  });
});
