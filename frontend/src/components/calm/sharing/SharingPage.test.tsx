import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ConnectorDescriptor, ConnectorStatus } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import { SharingPage } from './SharingPage';

type Network = ConnectorDescriptor['network'];

function descriptor(status: ConnectorStatus | null, network: Partial<Network> = {}): ConnectorDescriptor {
  return {
    id: 'community-tokens',
    display_name: 'Community Tokens',
    description: 'Share served models with the Community Tokens network.',
    controls: { allow_tools: { default: false }, vouched_only: { default: true }, concurrency: { max: 2 } },
    endpoints: [],
    host: { qualified: true, variant: 'linux-x86_64' },
    license: { spdx: 'AGPL-3.0', source: 'https://github.com/economyofwisdom/communitytokens.org' },
    network: {
      id: 'community-tokens',
      display_name: 'Community Tokens',
      homepage: 'https://communitytokens.org',
      default_server: 'https://communitytokens.org',
      server_override: true,
      discloses: ['the box name'],
      enroll_steps: [],
      ...network,
    },
    notice: { version: '2026-12-16', discloses: ['the box name', 'per-call counts and timings'] },
    secrets: [],
    sources: [],
    variants: [],
    status,
  };
}

function status(overrides: Partial<ConnectorStatus> = {}): ConnectorStatus {
  return {
    connector_id: 'community-tokens',
    enrolment: { state: 'not_enrolled' },
    in_flight: 0,
    install: {
      state: 'installed',
      source: 'development',
      repo: 'https://github.com/economyofwisdom/communitytokens.org',
      git_ref: 'main',
      commit: '5740cd4aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      go_version: '1.25.1',
      sha256: 'ab'.repeat(32),
      built_at: '2026-12-17T10:00:00Z',
    },
    malformed_lines: 0,
    unknown_events: 0,
    policy: {
      allow_tools: false,
      allowed_endpoints: ['chat'],
      endpoints: [
        { endpoint: 'chat', eligible: true },
        { endpoint: 'videos', eligible: false, reason: 'Shared video is not offered: the owner decided not to share video.' },
      ],
      models: [
        { model_id: 'llm/qwen', eligible: true },
        { model_id: 'llm/other', eligible: true },
        { model_id: 'llm/huge', eligible: false, reason: 'No preset can serve this model on this machine.' },
      ],
      notice_current: true,
      notice_version: '2026-12-16',
      picked_models: [{ model_id: 'llm/qwen', alias: 'qwen', served: false }],
      served_models: [],
      sharing: false,
      vouched_only: true,
    },
    session: { calls: [], refused_by_connector: [], tokens_in: 0, tokens_out: 0 },
    totals: { calls: [{ endpoint: 'chat', outcome: 'ok', count: 3 }], refused_by_connector: [], tokens_in: 120, tokens_out: 450 },
    state: { state: 'off', missing: [{ code: 'not_enrolled', reason: 'This box is not enrolled yet.' }] },
    ...overrides,
  };
}

const models = [{ id: 'llm/qwen', name: 'Qwen', category: 'llm' }, { id: 'llm/other', name: 'Other', category: 'llm' }] as ModelInfo[];

function installApi(initial: ConnectorStatus | null, network: Partial<Network> = {}) {
  let push: ((status: ConnectorStatus) => void) | null = null;
  const ok = (next?: ConnectorStatus) => Promise.resolve({ success: true, status: next ?? null });
  const api = {
    get_connectors: vi.fn(() => Promise.resolve({ success: true, connectors: [descriptor(initial, network)] })),
    open_url: vi.fn(() => Promise.resolve({ success: true })),
    onConnectorUpdate: vi.fn((callback: (status: ConnectorStatus) => void) => {
      push = callback;
      return () => undefined;
    }),
    install_connector: vi.fn(() => ok()),
    accept_connector_notice: vi.fn(() => ok()),
    start_connector_enrollment: vi.fn(() => Promise.resolve({ success: false, reason: 'No picked model is being served, so the box cannot enrol yet.' })),
    cancel_connector_enrollment: vi.fn(() => ok()),
    set_connector_sharing: vi.fn(() => ok()),
    set_connector_policy: vi.fn(() => ok()),
    remove_connector_enrollment: vi.fn(() => ok()),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  return { api, push: (next: ConnectorStatus) => act(() => push?.(next)) };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

describe('SharingPage', () => {
  it('offers install and shows the build stage while it runs', async () => {
    const { api, push } = installApi(status({ install: { state: 'not_installed' } }));
    render(<SharingPage libraryModels={models} />);
    fireEvent.click(await screen.findByTestId('connector-install'));
    expect(api.install_connector).toHaveBeenCalledWith('community-tokens');
    push(status({ install: { state: 'installing', stage: 'go build' } }));
    expect(screen.getByTestId('connector-install-progress')).toHaveTextContent('go build');
  });

  it('names served models by the alias the network sees, never the library id', async () => {
    const base = status();
    installApi(
      status({
        policy: {
          ...base.policy,
          served_models: [
            { model_id: 'llm/qwen', shared_as: 'qwen', endpoints: ['chat'] },
            { model_id: 'llm/other', endpoints: ['chat'] },
          ],
        },
      }),
    );
    render(<SharingPage libraryModels={models} />);
    const shared = await screen.findByTestId('connector-shared-served');
    expect(shared).toHaveTextContent(/^qwen$/);
  });

  it('shows provenance and licence once installed', async () => {
    installApi(status());
    render(<SharingPage libraryModels={models} />);
    const provenance = await screen.findByTestId('connector-provenance');
    expect(provenance).toHaveTextContent('Development build');
    expect(provenance).toHaveTextContent('AGPL-3.0');
    expect(provenance).toHaveTextContent('5740cd4aaaaa');
    expect(provenance).toHaveTextContent('https://github.com/economyofwisdom/communitytokens.org');
  });

  it('shows the notice when it is not current and accepts its version', async () => {
    const base = status();
    const { api } = installApi(status({ policy: { ...base.policy, notice_current: false } }));
    render(<SharingPage libraryModels={models} />);
    const notice = await screen.findByTestId('connector-notice');
    expect(within(notice).getByTestId('connector-notice-discloses')).toHaveTextContent('per-call counts and timings');
    fireEvent.click(within(notice).getByTestId('connector-notice-accept'));
    expect(api.accept_connector_notice).toHaveBeenCalledWith('community-tokens', '2026-12-16');
  });

  it('enrols with the invite code and server, and shows the backend refusal', async () => {
    const { api } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    fireEvent.change(await screen.findByTestId('connector-invite-code'), { target: { value: ' INV-1 ' } });
    fireEvent.change(screen.getByTestId('connector-server'), { target: { value: 'http://127.0.0.1:8080' } });
    fireEvent.click(screen.getByTestId('connector-enrol'));
    expect(api.start_connector_enrollment).toHaveBeenCalledWith('community-tokens', 'INV-1', 'http://127.0.0.1:8080');
    expect(await screen.findByTestId('connector-refusal')).toHaveTextContent('No picked model is being served');
  });

  it('shows the network’s enrolment guidance and links to the page that issues the code', async () => {
    const enrollUrl = 'https://communitytokens.org/#share-your-computer';
    const { api } = installApi(status(), {
      enroll_url: enrollUrl,
      enroll_code_label: 'Enrolment code',
      enroll_steps: ['Get an invite.', 'Enter it on the page.', 'Paste the one-time code here.'],
    });
    render(<SharingPage libraryModels={models} />);
    const field = await screen.findByLabelText(/Enrolment code/);
    expect(field).toBe(screen.getByTestId('connector-invite-code'));
    expect(screen.queryByText('Invite code')).not.toBeInTheDocument();
    const steps = screen.getByTestId('connector-enrol-steps');
    expect(steps.tagName).toBe('OL');
    expect(within(steps).getAllByRole('listitem').map((item) => item.textContent)).toEqual([
      'Get an invite.',
      'Enter it on the page.',
      'Paste the one-time code here.',
    ]);
    expect(field).toHaveAccessibleDescription('Get an invite. Enter it on the page. Paste the one-time code here.');
    const link = screen.getByRole('link', { name: 'Get your code' });
    expect(link).toHaveAttribute('href', enrollUrl);
    fireEvent.click(link);
    await waitFor(() => expect(api.open_url).toHaveBeenCalledWith(enrollUrl));
    // The page serves only the default gateway; another server has its own.
    fireEvent.change(screen.getByTestId('connector-server'), { target: { value: 'https://other.example' } });
    expect(screen.queryByRole('link', { name: 'Get your code' })).not.toBeInTheDocument();
  });

  it('falls back to the generic wording when the network gives no guidance', async () => {
    installApi(status());
    render(<SharingPage libraryModels={models} />);
    const field = await screen.findByLabelText(/Invite code/);
    expect(field).toBe(screen.getByTestId('connector-invite-code'));
    expect(field).not.toHaveAttribute('aria-describedby');
    expect(screen.queryByTestId('connector-enrol-steps')).not.toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Get your code' })).not.toBeInTheDocument();
  });

  it('sends the confirmation back to the tab that issued the code, not a new page', async () => {
    installApi(status({
      enrolment: { state: 'enrolling' },
      state: { state: 'awaiting_confirmation', confirm_code: 'K7-42Q', expires_at: '2026-12-17T10:05:00Z' },
    }), { enroll_url: 'https://communitytokens.org/#share-your-computer' });
    render(<SharingPage libraryModels={models} />);
    const enrolling = await screen.findByTestId('connector-enrolling');
    // A new tab of the network's page cannot confirm: the enrolment lives in the tab that started it.
    expect(enrolling).toHaveTextContent('in the browser tab where you got your code');
    expect(within(enrolling).queryByRole('link')).not.toBeInTheDocument();
  });

  it('shows the confirmation code with its expiry and offers cancel', async () => {
    const { api } = installApi(status({
      enrolment: { state: 'enrolling' },
      state: { state: 'awaiting_confirmation', confirm_code: 'K7-42Q', expires_at: '2026-12-17T10:05:00Z' },
    }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-confirm-code')).toHaveTextContent('K7-42Q');
    expect(screen.getByTestId('connector-confirm-expiry')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('connector-enrol-cancel'));
    expect(api.cancel_connector_enrollment).toHaveBeenCalledWith('community-tokens');
  });

  it('shows where the token lives and warns that removal leaves the box registered', async () => {
    const { api } = installApi(status({
      enrolment: {
        state: 'enrolled', box_name: 'orange-box', server: 'http://127.0.0.1:8080', enrolled_at: '2026-12-17T10:00:00Z',
        token: 'session', token_reason: 'The OS keychain is not reachable.',
      },
    }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-token-place')).toHaveTextContent('this session only');
    expect(screen.getByTestId('connector-token-place')).toHaveTextContent('The OS keychain is not reachable.');
    fireEvent.click(screen.getByTestId('connector-remove-enrolment'));
    expect(screen.getByTestId('connector-remove-warning')).toHaveTextContent('stays registered on Community Tokens');
    fireEvent.click(screen.getByTestId('connector-remove-enrolment-confirm'));
    expect(api.remove_connector_enrollment).toHaveBeenCalledWith('community-tokens');
  });

  it('stops sharing by draining by default, aborts on stop now, and shows what the drain waits on', async () => {
    const base = status();
    const { api, push } = installApi(status({ policy: { ...base.policy, sharing: true }, state: { state: 'online' } }));
    render(<SharingPage libraryModels={models} />);
    fireEvent.click(await screen.findByTestId('connector-stop'));
    expect(api.set_connector_sharing).toHaveBeenLastCalledWith('community-tokens', false, false);
    await waitFor(() => expect(screen.getByTestId('connector-stop-now')).toBeEnabled());
    fireEvent.click(screen.getByTestId('connector-stop-now'));
    expect(screen.getByTestId('connector-stop-now')).toBeDisabled();
    await waitFor(() => expect(api.set_connector_sharing).toHaveBeenLastCalledWith('community-tokens', false, true));
    push(status({ policy: { ...base.policy, sharing: true }, state: { state: 'stopping', waiting_on: ['chat call 1'] } }));
    expect(screen.getByTestId('connector-draining')).toHaveTextContent('waiting on chat call 1');
  });

  it('renders backend eligibility and reasons for endpoints without deciding them', async () => {
    const base = status();
    // The backend says videos is ineligible even though it is in the allowed list.
    installApi(status({ policy: { ...base.policy, allowed_endpoints: ['chat', 'videos'] } }));
    render(<SharingPage libraryModels={models} />);
    const videos = await screen.findByTestId('connector-endpoint-videos');
    expect(videos).toBeDisabled();
    expect(videos).not.toBeChecked();
    expect(screen.getByTestId('connector-endpoint-reason-videos')).toHaveTextContent('owner decided not to share video');
    expect(screen.getByTestId('connector-endpoint-chat')).toBeChecked();
  });

  it('picks models, shows served state, and sends policy changes to the backend', async () => {
    const { api } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-model-served-llm/qwen')).toHaveTextContent('Not served now');
    fireEvent.click(screen.getByTestId('connector-model-llm/other'));
    expect(api.set_connector_policy).toHaveBeenLastCalledWith({
      connector_id: 'community-tokens',
      picked_models: [{ model_id: 'llm/qwen', alias: 'qwen' }, { model_id: 'llm/other' }],
    });
    const alias = screen.getByTestId('connector-alias-llm/qwen');
    fireEvent.change(alias, { target: { value: 'qwen-small' } });
    fireEvent.blur(alias);
    await waitFor(() => expect(api.set_connector_policy).toHaveBeenLastCalledWith({
      connector_id: 'community-tokens',
      picked_models: [{ model_id: 'llm/qwen', alias: 'qwen-small' }],
    }));
    expect(screen.getByTestId('connector-allow-tools')).toHaveAttribute('aria-checked', 'false');
    expect(screen.getByTestId('connector-vouched-only')).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(screen.getByTestId('connector-allow-tools'));
    await waitFor(() => expect(api.set_connector_policy).toHaveBeenLastCalledWith({ connector_id: 'community-tokens', allow_tools: true }));
  });

  it('shows status reasons live: owner active, no served models, reconnecting, last error and totals', async () => {
    const { push } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-missing')).toHaveTextContent('This box is not enrolled yet.');
    expect(screen.getByTestId('connector-totals')).toHaveTextContent('3 calls, 120 in / 450 out tokens');
    push(status({ state: { state: 'paused', reason: 'owner_active' } }));
    expect(screen.getByTestId('connector-state')).toHaveTextContent('You are using this machine');
    push(status({ state: { state: 'online' }, shared_models_reason: 'No picked model is being served now.' }));
    expect(screen.getByTestId('connector-shared-models-reason')).toHaveTextContent('No picked model is being served now.');
    push(status({
      state: { state: 'reconnecting', retry_in_ms: 4000 },
      last_error: { message: 'gateway closed the connection', time: '2026-12-17T10:00:00Z' },
    }));
    expect(screen.getByTestId('connector-state')).toHaveTextContent('Next try in 4 s');
    expect(screen.getByTestId('connector-last-error')).toHaveTextContent('gateway closed the connection');
    push(status({ state: { state: 'reconnecting', retry_in_ms: 1000, reason: 'box switched off by the gateway steward' } }));
    expect(screen.getByTestId('connector-state')).toHaveTextContent('box switched off by the gateway steward. Next try in 1 s');
  });

  it('keeps a streamed status that arrives while the snapshot is loading', async () => {
    let resolve: (value: unknown) => void = () => undefined;
    const { api, push } = installApi(status());
    api.get_connectors.mockImplementationOnce(() => new Promise((r) => { resolve = r; }) as never);
    render(<SharingPage libraryModels={models} />);
    push(status({ state: { state: 'online' } }));
    await act(async () => resolve({ success: true, connectors: [descriptor(status())] }));
    expect(screen.getByTestId('connector-state')).toHaveTextContent('Online');
  });

  it('lists only the backend model list, disables ineligible models with their reason, and keeps an ineligible pick removable', async () => {
    const base = status();
    const { api } = installApi(status({
      policy: {
        ...base.policy,
        models: [
          { model_id: 'llm/qwen', eligible: false, reason: 'Its runtime cannot serve shared calls.' },
          { model_id: 'llm/huge', eligible: false, reason: 'No preset can serve this model on this machine.' },
        ],
      },
    }));
    // The library holds a model the backend does not list; it must not appear.
    render(<SharingPage libraryModels={[...models, { id: 'llm/unlisted', name: 'Unlisted', category: 'llm' }]} />);
    const huge = await screen.findByTestId('connector-model-llm/huge');
    expect(huge).toBeDisabled();
    expect(screen.getByTestId('connector-model-reason-llm/huge')).toHaveTextContent('No preset can serve this model');
    expect(screen.queryByTestId('connector-model-llm/unlisted')).toBeNull();
    expect(screen.queryByTestId('connector-model-llm/other')).toBeNull();
    const picked = screen.getByTestId('connector-model-llm/qwen');
    expect(picked).toBeChecked();
    expect(picked).toBeEnabled();
    expect(screen.getByTestId('connector-model-reason-llm/qwen')).toHaveTextContent('Its runtime cannot serve shared calls.');
    fireEvent.click(picked);
    expect(api.set_connector_policy).toHaveBeenLastCalledWith({ connector_id: 'community-tokens', picked_models: [] });
  });

  it('keeps a pick the backend no longer lists so it can be dropped, without inventing a reason', async () => {
    const base = status();
    const { api } = installApi(status({ policy: { ...base.policy, models: [] } }));
    render(<SharingPage libraryModels={models} />);
    const picked = await screen.findByTestId('connector-model-llm/qwen');
    expect(picked).toBeChecked();
    expect(picked).toBeEnabled();
    expect(screen.queryByTestId('connector-model-reason-llm/qwen')).toBeNull();
    fireEvent.click(picked);
    expect(api.set_connector_policy).toHaveBeenLastCalledWith({ connector_id: 'community-tokens', picked_models: [] });
  });
});
