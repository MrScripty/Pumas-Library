import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type {
  ConnectorCloudModelsOutcome,
  ConnectorCloudProvider,
  ConnectorDescriptor,
  ConnectorPickedCloudModel,
  ConnectorPolicy,
} from '@pumas/desktop-contract';
import { CloudSharing } from './CloudSharing';

const descriptor = { id: 'community-tokens', network: { display_name: 'Community Tokens' } } as ConnectorDescriptor;
const BUDGET_MISSING = 'Community Tokens needs a budget in US dollars of its own for OpenAI. Set one to share this model.';
const LEADS_BACK = 'It comes from the network it would be shared with, so it is never offered there.';

type Run = Parameters<typeof CloudSharing>[0]['run'];

function provider(overrides: Partial<ConnectorCloudProvider> = {}): ConnectorCloudProvider {
  return {
    provider_id: 'openai',
    name: 'OpenAI',
    notice: {
      version: 'v1-community-tokens-2026-12-25',
      accepted: false,
      lines: ['Prompts of strangers go to OpenAI under your account.', 'You pay and answer for them.'],
      terms_url: 'https://openai.com/policies/services-agreement/',
      privacy_policy_url: 'https://openai.com/policies/privacy-policy/',
    },
    ...overrides,
  };
}

function setup({ providers = [provider()], picked = [], busy = false, run = vi.fn(() => Promise.resolve(true)) }: {
  providers?: ConnectorCloudProvider[];
  picked?: ConnectorPickedCloudModel[];
  busy?: boolean;
  run?: ReturnType<typeof vi.fn<Run>>;
} = {}) {
  const outcome: ConnectorCloudModelsOutcome = {
    success: true,
    providers,
    models: [
      { model_id: 'openai:no-price', provider_id: 'openai', name: 'No price', eligible: false, refusal: { code: 'cost_unknown', reason: 'Its price is not known.' } },
      { model_id: 'openai:small', provider_id: 'openai', name: 'Small', eligible: true, most_per_request: '0.0125' },
      { model_id: 'openai:large', provider_id: 'openai', name: 'Large', eligible: true, most_per_request: '1.5' },
    ],
  };
  let update: (() => void) | undefined;
  const api = {
    list_connector_cloud_models: vi.fn(() => Promise.resolve(outcome)),
    set_remote_provider: vi.fn((): Promise<unknown> => Promise.resolve({ success: true })),
    set_connector_policy: vi.fn(() => Promise.resolve({ success: true })),
    get_budgets: vi.fn(() => Promise.resolve({ success: true, reason: null, budgets: [] })),
    get_access_policy: vi.fn(() => Promise.resolve({ success: true, policy: null })),
    onRemoteProviderUpdate: vi.fn((callback: () => void) => {
      update = callback;
      return () => undefined;
    }),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  const policy = { picked_cloud_models: picked } as unknown as ConnectorPolicy;
  const page = (isBusy: boolean) => <CloudSharing descriptor={descriptor} policy={policy} busy={isBusy} run={run} />;
  const { rerender } = render(page(busy));
  const sent = async () => {
    const command = (run.mock.calls as unknown as [(client: typeof api) => Promise<unknown>][]).at(-1)?.[0];
    await command?.(api);
    return api.set_connector_policy.mock.calls.at(-1) as unknown as [unknown];
  };
  return { api, run, sent, finish: () => rerender(page(false)), update: () => act(() => update?.()) };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

describe('CloudSharing', () => {
  it('changes no name while the list of shared models is being changed', () => {
    setup({ picked: [{ model_id: 'openai:large', alias: 'big', offered: true }], busy: true });
    expect(screen.getByTestId('connector-alias-openai:large')).toBeDisabled();
  });

  it('stops sharing all models that were unticked while another change ran', async () => {
    const user = userEvent.setup();
    const large = { model_id: 'openai:large', alias: 'big', offered: true };
    const others = ['small', 'tiny', 'kept'].map((alias) => ({ ...large, model_id: `openai:${alias}`, alias }));
    const { run, sent, finish } = setup({ picked: [large, ...others], busy: true });
    const box = (id: string) => within(screen.getByTestId(`connector-cloud-pick-openai:${id}`)).getByRole('checkbox');
    for (const id of ['large', 'small', 'tiny', 'kept', 'kept']) await user.click(box(id));
    expect(box('small')).not.toBeChecked();
    expect(box('kept')).toBeChecked();
    expect(screen.getAllByText('Stopping…')).toHaveLength(3);
    expect(run).not.toHaveBeenCalled();
    finish();
    expect(run).toHaveBeenCalledTimes(1);
    expect(await sent()).toEqual([expect.objectContaining({ picked_cloud_models: [{ model_id: 'openai:kept', alias: 'kept' }] })]);
  });

  it('asks to accept the notice of each provider, with its terms, before a model can be shared', async () => {
    const user = userEvent.setup();
    const { api, run } = setup();
    const notice = await screen.findByTestId('connector-cloud-notice-openai');
    expect(notice).toHaveTextContent('Prompts of strangers go to OpenAI under your account.');
    expect(within(notice).getByRole('link', { name: 'Terms of OpenAI' })).toHaveAttribute('href', 'https://openai.com/policies/services-agreement/');
    await user.click(screen.getByText('Choose a model'));
    expect(screen.getByRole('button', { name: 'Share Small' })).toBeDisabled();
    const asked = api.list_connector_cloud_models.mock.calls.length;
    await user.click(within(notice).getByRole('button', { name: 'I accept this for OpenAI on Community Tokens' }));
    expect(api.set_remote_provider).toHaveBeenCalledWith({
      provider_id: 'openai',
      accept_sharing_notice: { connector_id: 'community-tokens', version: 'v1-community-tokens-2026-12-25' },
    });
    expect(run).not.toHaveBeenCalled();
    await waitFor(() => expect(api.list_connector_cloud_models.mock.calls.length).toBeGreaterThan(asked));
  });

  it('shows why the backend refused the notice', async () => {
    const user = userEvent.setup();
    const { api } = setup();
    api.set_remote_provider.mockResolvedValue({ success: false, reason: 'The notice has changed. Read it again.' });
    await user.click(await screen.findByRole('button', { name: /I accept this/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The notice has changed. Read it again.');
  });

  it('says which budget is missing and shares nothing without it', async () => {
    const user = userEvent.setup();
    const accepted = { ...provider().notice, accepted: true };
    setup({ providers: [provider({ notice: accepted, budget_missing: BUDGET_MISSING })] });
    expect(await screen.findByTestId('connector-cloud-missing-openai')).toHaveTextContent(BUDGET_MISSING);
    expect(screen.getByTestId('connector-cloud-budget')).toHaveTextContent('What Community Tokens may spend');
    await user.click(screen.getByText('Choose a model'));
    expect(screen.getByRole('button', { name: 'Share Small' })).toBeDisabled();
  });

  it('shares one named model and keeps the others', async () => {
    const user = userEvent.setup();
    const accepted = { ...provider().notice, accepted: true };
    const large = { model_id: 'openai:large', alias: 'big', offered: true, most_per_request: '1.5' };
    const { sent } = setup({ providers: [provider({ notice: accepted })], picked: [large] });
    await user.click(await screen.findByText('Choose a model'));
    expect(screen.getByText('2 of 3 can be shared')).toBeInTheDocument();
    // What can be shared is first, and a shared one is not offered again.
    const rows = screen.getAllByTestId(/^connector-cloud-model-/);
    expect(rows.map((row) => row.dataset['testid'])).toEqual(['connector-cloud-model-openai:small', 'connector-cloud-model-openai:no-price']);
    expect(rows[0]).toHaveTextContent('Up to $0.0125 per request');
    expect(rows[1]).toHaveTextContent('Its price is not known.');
    expect(screen.getByRole('button', { name: 'Share No price' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Share Small' }));
    expect(await sent()).toEqual([{
      connector_id: 'community-tokens',
      picked_cloud_models: [{ model_id: 'openai:large', alias: 'big' }, { model_id: 'openai:small' }],
    }]);
  });

  it('shows beside the models why the backend refused to share one', async () => {
    const user = userEvent.setup();
    const reason = 'cloud models are shared for chat only, so allow chat requests first';
    const accepted = { ...provider().notice, accepted: true };
    const run = vi.fn(async (command: Parameters<Run>[0]) => (
      (await command({ set_connector_policy: () => Promise.resolve({ success: false, reason }) } as never)).success
    ));
    setup({ providers: [provider({ notice: accepted })], run });
    await user.click(await screen.findByText('Choose a model'));
    await user.click(screen.getByRole('button', { name: 'Share Small' }));
    expect(await within(screen.getByTestId('connector-cloud-provider-openai')).findByRole('alert')).toHaveTextContent(reason);
  });

  it('shows a withdrawn model with the reason, and stops sharing it', async () => {
    const user = userEvent.setup();
    const spent = {
      model_id: 'openai:large', alias: 'large', offered: false,
      refusal: { code: 'budget_spent' as const, reason: 'The budget has no room for one more request until 1 January.' },
    };
    const { sent } = setup({ picked: [spent] });
    const row = await screen.findByTestId('connector-cloud-pick-openai:large');
    expect(row).toHaveTextContent('Withdrawn');
    expect(row).toHaveTextContent('The budget has no room for one more request until 1 January.');
    await user.click(within(row).getByRole('checkbox'));
    expect(await sent()).toEqual([{ connector_id: 'community-tokens', picked_cloud_models: [] }]);
  });

  it('offers nothing of a provider that leads back to the network', async () => {
    setup({ providers: [provider({ refused: LEADS_BACK })] });
    expect(await screen.findByTestId('connector-cloud-refused-openai')).toHaveTextContent(LEADS_BACK);
    expect(screen.queryByText('Choose a model')).toBeNull();
    expect(screen.queryByTestId('connector-cloud-budget')).toBeNull();
  });

  it('asks again when a provider changes', async () => {
    const { api, update } = setup();
    await waitFor(() => expect(api.list_connector_cloud_models).toHaveBeenCalledTimes(1));
    update();
    await waitFor(() => expect(api.list_connector_cloud_models).toHaveBeenCalledTimes(2));
  });
});
