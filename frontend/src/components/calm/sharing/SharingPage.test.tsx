import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { ConnectorBuild, ConnectorDescriptor, ConnectorEnrollmentCodeOutcome, ConnectorInstallOption, ConnectorOffer, ConnectorStatus } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import { SharingPage as Page } from './SharingPage';

type PageProps = Parameters<typeof Page>[0];
/** The page on the light theme unless a test picks one. */
function SharingPage(props: Omit<PageProps, 'theme'> & { theme?: PageProps['theme'] }) {
  return <Page theme="light" {...props} />;
}

type Network = ConnectorDescriptor['network'];

const READY_MADE: ConnectorInstallOption = {
  source: 'upstream-download', kind: 'download', default: true, from: 'communitytokens.org', needs: [], qualified: true,
};
const FROM_SOURCE: ConnectorInstallOption = {
  source: 'upstream-main', kind: 'development', default: false, from: 'economyofwisdom/communitytokens.org', needs: ['git', 'go'], qualified: true,
};
const COMMIT = '5740cd4aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
/** A build Pumas 0.9 made, which was never asked for its version. */
const BUILD: ConnectorBuild = { source: 'development', label: '5740cd4 (main)', sha256: 'ab'.repeat(32), built_at: '2026-12-17T10:00:00Z' };
const DOWNLOAD: ConnectorBuild = { source: 'download', label: 'ct-agent 0.1.30 (b786887)', sha256: 'cd'.repeat(32), built_at: '2026-12-28T10:00:00Z' };
const DOWNLOADED = {
  state: 'installed' as const, ...DOWNLOAD, version: DOWNLOAD.label, url: 'https://communitytokens.org/dl/ct-agent-linux-amd64',
  repo: '', git_ref: '', commit: '', go_version: '',
};
const OFFER: ConnectorOffer = {
  source: 'upstream-download', version: 'ct-agent 0.1.31 (c897998)', sha256: 'ef'.repeat(32),
  url: 'https://communitytokens.org/dl/ct-agent-linux-amd64', installed: false,
};

function descriptor(
  status: ConnectorStatus | null,
  network: Partial<Network> = {},
  overrides: Partial<ConnectorDescriptor> = {},
): ConnectorDescriptor {
  return {
    id: 'community-tokens',
    display_name: 'Community Tokens',
    description: 'Share served models with the Community Tokens network.',
    controls: { allow_tools: { default: false }, vouched_only: { default: true }, concurrency: { max: 2 } },
    endpoints: [],
    host: { qualified: true, offered: true, variant: 'linux-x86_64-download' },
    install_options: [READY_MADE, FROM_SOURCE],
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
    notice: { version: '2026-12-16', discloses: ['box_name', 'computer_name', 'hardware_chip_memory_gpu_os', 'per_call_counts_timings'] },
    image: 'community-tokens-icon.png',
    image_credit: 'Community Tokens logo © Economy of Wisdom Foundation, CC BY-NC-ND 4.0',
    secrets: [],
    sources: [],
    variants: [],
    status,
    ...overrides,
  };
}

function status(overrides: Partial<ConnectorStatus> = {}): ConnectorStatus {
  return {
    connector_id: 'community-tokens',
    enrolment: { state: 'not_enrolled' },
    in_flight: 0,
    install: {
      state: 'installed',
      ...BUILD,
      repo: 'https://github.com/economyofwisdom/communitytokens.org',
      git_ref: 'main',
      commit: COMMIT,
      go_version: '1.25.1',
    },
    links: [
      { label: 'Website', url: 'https://communitytokens.org/' },
      { label: 'Live network', url: 'https://communitytokens.org/dashboard' },
    ],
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

function installApi(
  initial: ConnectorStatus | null,
  network: Partial<Network> = {},
  overrides: Partial<ConnectorDescriptor> = {},
) {
  let push: ((status: ConnectorStatus) => void) | null = null;
  const ok = (next?: ConnectorStatus) => Promise.resolve({ success: true, status: next ?? null });
  const api = {
    get_connectors: vi.fn(() => Promise.resolve({ success: true, connectors: [descriptor(initial, network, overrides)] })),
    open_url: vi.fn(() => Promise.resolve({ success: true })),
    onConnectorUpdate: vi.fn((callback: (status: ConnectorStatus) => void) => {
      push = callback;
      return () => undefined;
    }),
    install_connector: vi.fn(() => ok()),
    restore_connector_install: vi.fn(() => ok()),
    list_connector_versions: vi.fn(() => Promise.resolve<unknown>({ success: true, versions: [], reason: null })),
    accept_connector_notice: vi.fn(() => ok()),
    read_connector_enrollment_code: vi.fn(() => Promise.resolve<ConnectorEnrollmentCodeOutcome>({ success: true, reason: null, server_refused: false, command: false, server: null })),
    start_connector_enrollment: vi.fn(() => Promise.resolve({ success: false, reason: 'No picked model is being served, so the box cannot enrol yet.' })),
    cancel_connector_enrollment: vi.fn(() => ok()),
    set_connector_sharing: vi.fn(() => ok()),
    set_connector_policy: vi.fn(() => ok()),
    remove_connector_enrollment: vi.fn(() => ok()),
    list_connector_cloud_models: vi.fn(() => Promise.resolve({ success: true, providers: [], models: [] })),
    get_access_policy: vi.fn(() => Promise.resolve({ success: true, policy: null })),
    get_budgets: vi.fn(() => Promise.resolve({ success: true, reason: null, budgets: [] })),
    onRemoteProviderUpdate: vi.fn(() => () => undefined),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  return { api, push: (next: ConnectorStatus) => act(() => push?.(next)) };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});


const ENROLL_URL = 'https://communitytokens.org/#share-your-computer';

describe('SharingPage: install', () => {
  it('shows a connector that is not installed like an engine that is not, with licence and source', async () => {
    const { api } = installApi(status({ install: { state: 'not_installed' } }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByRole('heading', { level: 1, name: 'Community Tokens is not installed' })).toBeInTheDocument();
    expect(screen.getByText('Share served models with the Community Tokens network.')).toBeInTheDocument();
    const meta = screen.getByTestId('connector-meta');
    expect(meta).toHaveTextContent('AGPL-3.0');
    expect(within(meta).getByRole('link', { name: 'Source' })).toHaveAttribute('href', 'https://github.com/economyofwisdom/communitytokens.org');
    // Nothing that needs an install shows yet.
    expect(screen.queryByTestId('connector-enrolment')).toBeNull();
    expect(screen.queryByTestId('connector-start')).toBeNull();
    fireEvent.click(screen.getByTestId('connector-install'));
    expect(api.install_connector).toHaveBeenCalledWith('community-tokens');
  });

  it('shows the build as the shared progress bar, with the stage in words and its step', async () => {
    const { push } = installApi(status({ install: { state: 'not_installed' } }));
    render(<SharingPage libraryModels={models} />);
    await screen.findByTestId('connector-install');
    push(status({ install: { state: 'installing', source: 'development', stage: 'fetch', step: 3, steps: 6 } }));
    const bar = screen.getByRole('progressbar', { name: 'Community Tokens install' });
    expect(bar).toHaveAttribute('aria-valuenow', '33');
    expect(bar).toHaveAttribute('aria-valuetext', 'Fetching the source, step 3 of 6');
    expect(screen.getByTestId('connector-install-progress')).toHaveTextContent('Fetching the source · 3 of 6');
    expect(screen.queryByTestId('connector-install')).toBeNull();
    // A stage this build has no words for shows as the backend named it.
    push(status({ install: { state: 'installing', source: 'download', stage: 'sign_binary', step: 7, steps: 7 } }));
    expect(screen.getByTestId('connector-install-progress')).toHaveTextContent('Sign binary · 7 of 7');
    // A ready-made program is downloaded, not built.
    push(status({ install: { state: 'installing', source: 'download', stage: 'fetch', step: 2, steps: 3 } }));
    expect(screen.getByTestId('connector-install-progress')).toHaveTextContent('Downloading · 2 of 3');
  });

  it('installs the ready-made program by default, with no word of git or Go, and builds only when chosen', async () => {
    const { api } = installApi(status({ install: { state: 'not_installed' } }));
    render(<SharingPage libraryModels={models} />);
    const install = await screen.findByTestId('connector-install');
    expect(install).toHaveAccessibleDescription('Downloads the ready-made program from communitytokens.org');
    fireEvent.click(install);
    expect(api.install_connector).toHaveBeenLastCalledWith('community-tokens');
    const build = screen.getByRole('button', { name: 'Build from source' });
    expect(build).toHaveAccessibleDescription('Builds it from source on this machine. Needs git and Go');
    await waitFor(() => expect(build).toBeEnabled());
    fireEvent.click(build);
    expect(api.install_connector).toHaveBeenLastCalledWith('community-tokens', undefined, 'upstream-main');
    // Nothing is asked of the site before there is an install.
    expect(api.list_connector_versions).not.toHaveBeenCalled();
  });

  it('shows a failed install with its stage and reason, and offers to try again', async () => {
    const { api } = installApi(status({ install: { state: 'failed', source: 'development', stage: 'check_go', reason: 'Go 1.27 or newer is needed; found go1.22.' } }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-install-failed')).toHaveTextContent('Checking the Go version failed: Go 1.27 or newer is needed; found go1.22.');
    fireEvent.click(screen.getByTestId('connector-install'));
    expect(screen.getByTestId('connector-install')).toHaveTextContent('Try again');
    // The same way again; the ready-made program is the other choice now.
    expect(api.install_connector).toHaveBeenCalledWith('community-tokens', undefined, 'upstream-main');
    const other = screen.getByRole('button', { name: 'Install from communitytokens.org' });
    await waitFor(() => expect(other).toBeEnabled());
    fireEvent.click(other);
    expect(api.install_connector).toHaveBeenLastCalledWith('community-tokens');
  });

  it('shows the backend reason on a host that is not qualified', async () => {
    installApi(status({ install: { state: 'not_installed' } }), {}, {
      host: { qualified: false, offered: false, reason: 'No qualified build for linux-aarch64.' },
      install_options: [],
    });
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-host-reason')).toHaveTextContent('No qualified build for linux-aarch64.');
  });

  it('shows a build once installed, its provenance on hover, and builds again when asked', async () => {
    const { api, push } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-version')).toHaveTextContent('5740cd4 (main)');
    // The provenance describes a focusable info button, for keyboard and screen reader users.
    const commit = screen.getByRole('button', { name: 'Build details' });
    expect(commit).toHaveAccessibleDescription(/Development build of https:\/\/github\.com\/economyofwisdom\/communitytokens\.org/);
    expect(commit).toHaveAccessibleDescription(new RegExp(`SHA-256 ${'ab'.repeat(32)}`));
    expect(commit).toHaveAccessibleDescription(/Go 1\.25\.1/);
    fireEvent.click(screen.getByTestId('connector-update'));
    expect(api.install_connector).toHaveBeenCalledWith('community-tokens', undefined, 'upstream-main');
    // While the update builds, the page stays and the bar sits in the version cell.
    push(status({ install: { state: 'installing', source: 'development', stage: 'build', step: 5, steps: 6, installed_commit: COMMIT, installed: BUILD } }));
    expect(within(screen.getByTestId('connector-version')).getByRole('progressbar', { name: 'Community Tokens update' }))
      .toHaveAttribute('aria-valuenow', '67');
    expect(screen.getByTestId('connector-enrolment')).toBeInTheDocument();
    push(status({ install: { state: 'failed', source: 'development', stage: 'build', reason: 'go build exited with 1', installed_commit: COMMIT, installed: BUILD } }));
    expect(screen.getByTestId('connector-install-failed')).toHaveTextContent('Update failed at building: go build exited with 1');
    expect(screen.getByTestId('connector-version')).toHaveTextContent('5740cd4 (main)');
  });

  it('shows the version of the ready-made program, and offers another one only when the site has it', async () => {
    const { api, push } = installApi(status({ install: DOWNLOADED }));
    api.list_connector_versions.mockResolvedValue({ success: true, versions: [], reason: null, offered: { ...OFFER, ...DOWNLOAD, version: DOWNLOAD.label, installed: true } });
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-version')).toHaveTextContent('ct-agent 0.1.30 (b786887)');
    expect(screen.getByRole('button', { name: 'Build details' }))
      .toHaveAccessibleDescription(/Downloaded from https:\/\/communitytokens\.org\/dl\/ct-agent-linux-amd64/);
    await waitFor(() => expect(api.list_connector_versions).toHaveBeenCalledTimes(1));
    expect(screen.queryByTestId('connector-offer')).toBeNull();
    expect(screen.queryByTestId('connector-update')).toBeNull();
    expect(screen.queryByTestId('connector-go-back')).toBeNull();

    // Asked again once another program is installed.
    api.list_connector_versions.mockResolvedValue({ success: true, versions: [], reason: null, offered: OFFER });
    push(status({ install: { ...DOWNLOADED, sha256: '12'.repeat(32) }, previous_install: DOWNLOAD }));
    const offer = await screen.findByTestId('connector-offer');
    expect(offer).toHaveTextContent('ct-agent 0.1.31 (c897998) is available. This one stays until the new one works');
    expect(api.install_connector).not.toHaveBeenCalled();
    fireEvent.click(within(offer).getByRole('button', { name: 'Update' }));
    expect(api.install_connector).toHaveBeenCalledWith('community-tokens');
    const back = screen.getByRole('button', { name: 'Go back' });
    expect(back).toHaveAccessibleDescription('Runs ct-agent 0.1.30 (b786887) again and keeps this one');
    await waitFor(() => expect(back).toBeEnabled());
    fireEvent.click(back);
    expect(api.restore_connector_install).toHaveBeenCalledWith('community-tokens');
  });

  it('looks for updates when the user asks and when the network says there is one', async () => {
    const { api, push } = installApi(status({ install: DOWNLOADED }));
    const newest = { success: true, versions: [], reason: null, offered: { ...OFFER, ...DOWNLOAD, version: DOWNLOAD.label, installed: true } };
    api.list_connector_versions.mockResolvedValue(newest);
    render(<SharingPage libraryModels={models} />);
    fireEvent.click(await screen.findByTestId('connector-check'));
    expect(screen.getByTestId('connector-check')).toBeDisabled();
    await waitFor(() => expect(screen.getByTestId('connector-check')).toBeEnabled());
    expect(api.list_connector_versions).toHaveBeenCalledTimes(2);
    expect(screen.getByTestId('connector-version')).toHaveTextContent('Newest');

    api.list_connector_versions.mockResolvedValue({ ...newest, offered: OFFER });
    push(status({
      install: DOWNLOADED,
      network_notice: { code: 'update_available', message: 'ct-agent 0.1.31 is available', about_update: true, time: '2026-12-17T10:00:00Z' },
    }));
    expect(within(await screen.findByTestId('connector-offer')).getByRole('button', { name: 'Update' })).toBeEnabled();
    expect(screen.queryByTestId('connector-check')).toBeNull();
    expect(api.list_connector_versions).toHaveBeenCalledTimes(3);
    expect(api.install_connector).not.toHaveBeenCalled();
  });

  it('offers the ready-made program to who has a build', async () => {
    const { api, push } = installApi(status());
    api.list_connector_versions.mockResolvedValue({ success: true, versions: [], reason: null, offered: OFFER });
    render(<SharingPage libraryModels={models} />);
    const offer = await screen.findByTestId('connector-offer');
    expect(offer).toHaveTextContent('available ready-made. You can go back to this build.');
    push(status({ enrolment: { state: 'enrolled', server: 'https://communitytokens.org', box_name: 'testbox', enrolled_at: '2026-12-17T10:00:00Z', token: 'keychain' } }));
    expect(offer).toHaveTextContent('Your enrolment stays, and you can go back to this build.');
    fireEvent.click(within(offer).getByRole('button', { name: 'Use the ready-made one' }));
    expect(api.install_connector).toHaveBeenCalledWith('community-tokens');
  });

  it('says why newer versions could not be looked up, and looks again when asked', async () => {
    const { api } = installApi(status({ install: DOWNLOADED }));
    api.list_connector_versions.mockResolvedValue({ success: false, reason: 'the site answered 503' });
    render(<SharingPage libraryModels={models} />);
    const error = await screen.findByTestId('connector-offer-error');
    expect(error).toHaveTextContent('the site answered 503');
    api.list_connector_versions.mockResolvedValue({ success: true, versions: [], reason: null, offered: OFFER });
    fireEvent.click(within(error).getByRole('button', { name: 'Check again' }));
    expect(await screen.findByTestId('connector-offer')).toBeInTheDocument();
    expect(screen.queryByTestId('connector-offer-error')).toBeNull();
  });
});

describe('SharingPage: mark', () => {
  it('shows the manifest mark whole and credits it in its name and tooltip', async () => {
    installApi(status());
    const { container } = render(<SharingPage libraryModels={models} />);
    const mark = await screen.findByRole('img', { name: 'Community Tokens logo © Economy of Wisdom Foundation, CC BY-NC-ND 4.0' });
    expect(mark.querySelector('img')).toHaveAttribute('src', './community-tokens-icon.png');
    expect(mark.querySelector('img')).toHaveClass('raster');
    fireEvent.mouseEnter(mark);
    expect(container.querySelector('.p-head h1')).toHaveTextContent('Community Tokens');
  });

  it('uses the dark image on the dark theme and a monogram without any', async () => {
    installApi(status(), {}, { image_dark: 'community-tokens-icon-dark.png' });
    const { unmount } = render(<SharingPage libraryModels={models} theme="dark" />);
    expect((await screen.findByTestId('connector-mark')).querySelector('img')).toHaveAttribute('src', './community-tokens-icon-dark.png');
    unmount();
    installApi(status(), {}, { image: undefined, image_credit: undefined });
    const { container } = render(<SharingPage libraryModels={models} />);
    await screen.findByTestId('connector-state');
    expect(screen.queryByTestId('connector-mark')).toBeNull();
    expect(container.querySelector('.p-head .engine img')).toBeNull();
    expect(container.querySelector('.p-head .engine .mono-glyph')).toHaveTextContent('C');
  });
});

describe('SharingPage: notice', () => {
  it('lists what the network sees in words, keeps the full notice behind a disclosure, and accepts its version', async () => {
    const base = status();
    const { api } = installApi(status({ policy: { ...base.policy, notice_current: false } }));
    render(<SharingPage libraryModels={models} />);
    const notice = await screen.findByTestId('connector-notice');
    const discloses = within(notice).getByTestId('connector-notice-discloses');
    expect(within(discloses).getAllByRole('listitem').map((item) => item.textContent)).toEqual([
      'This box’s name',
      'This computer’s name',
      'Its hardware: chip, memory, GPU and OS',
      'Call counts and timings',
    ]);
    const full = within(notice).getByTestId('connector-notice-full');
    expect(full.tagName).toBe('DETAILS');
    expect(full).not.toHaveAttribute('open');
    expect(full).toHaveTextContent('Strangers’ prompts and files run on this machine.');
    fireEvent.click(within(notice).getByTestId('connector-notice-accept'));
    expect(api.accept_connector_notice).toHaveBeenCalledWith('community-tokens', '2026-12-16');
  });

  // Issue #502: installed, the notice accepted, one model served, nothing picked or allowed.
  it('asks for models and request types first, and names what is missing before a code is sent', async () => {
    const reason = 'no request type is allowed: turn on at least one under "Requests"';
    const note = 'no model is picked: this box can enrol, and shares nothing until you pick one';
    const base = status();
    const fresh = (allowed: string[]) => status({
      policy: { ...base.policy, allowed_endpoints: allowed, picked_models: [], served_models: [{ model_id: 'llm/qwen', endpoints: ['chat'] }] },
      shared_models_reason: note,
      state: { state: 'off', missing: [
        { code: 'sharing_off', reason: 'sharing is off' },
        { code: 'not_enrolled', reason: 'this box is not enrolled' },
        ...(allowed.length ? [] : [{ code: 'no_endpoint_allowed' as const, reason, blocks_enrolment: true }]),
      ] },
    });
    const { api, push } = installApi(fresh([]));
    render(<SharingPage libraryModels={models} />);
    const enrolment = await screen.findByTestId('connector-enrolment');
    for (const before of ['connector-models', 'connector-cloud', 'connector-endpoints']) {
      expect(screen.getByTestId(before).compareDocumentPosition(enrolment)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    }
    // Only what keeps it from enrolling is listed there.
    const missing = within(enrolment).getByRole('list', { name: 'Before you enrol' });
    expect(within(missing).getAllByRole('listitem').map((item) => item.textContent)).toEqual([reason]);
    expect(within(enrolment).getByTestId('connector-enrol-note')).toHaveTextContent(note);
    expect(screen.getByRole('heading', { name: 'Requests' })).toBeInTheDocument();
    expect(screen.getByTestId('connector-endpoint-chat')).toHaveAttribute('aria-checked', 'false');

    fireEvent.change(screen.getByTestId('connector-invite-code'), { target: { value: 'INVITE1' } });
    const enrol = screen.getByTestId('connector-enrol');
    expect(enrol).toBeDisabled();
    expect(enrol).toHaveAccessibleDescription(reason);
    fireEvent.submit(enrol.closest('form') as HTMLFormElement);
    expect(api.start_connector_enrollment).not.toHaveBeenCalled();

    fireEvent.click(screen.getByTestId('connector-endpoint-chat'));
    expect(api.set_connector_policy).toHaveBeenCalledWith({ connector_id: 'community-tokens', allowed_endpoints: ['chat'] });
    push(fresh(['chat']));
    // The typed code is still there, and no picked model does not keep it from enrolling.
    expect(screen.queryByTestId('connector-enrol-missing')).toBeNull();
    expect(screen.getByTestId('connector-enrol-note')).toBeInTheDocument();
    await waitFor(() => expect(enrol).toBeEnabled());
    fireEvent.click(enrol);
    expect(api.start_connector_enrollment).toHaveBeenCalledWith('community-tokens', 'INVITE1', undefined);
  });

  it('hides the notice once its version is accepted', async () => {
    installApi(status());
    render(<SharingPage libraryModels={models} />);
    await screen.findByTestId('connector-enrolment');
    expect(screen.queryByTestId('connector-notice')).toBeNull();
  });
});

describe('SharingPage: the network’s pages', () => {
  it('links to them in the quiet line, before and after installing, and opens them in the browser', async () => {
    const { api, push } = installApi(status({ install: { state: 'not_installed' } }));
    render(<SharingPage libraryModels={models} />);
    const names = () => within(screen.getByTestId('connector-meta')).getAllByRole('link').map((link) => link.textContent);
    await screen.findByTestId('connector-install');
    expect(names()).toEqual(['Source', 'Website', 'Live network']);
    push(status());
    expect(names()).toEqual(['Source', 'Website', 'Live network']);
    push(status({ links: [
      { label: 'Website', url: 'http://127.0.0.1:8080/' },
      { label: 'Live network', url: 'http://127.0.0.1:8080/dashboard' },
      { label: 'This computer', url: 'http://127.0.0.1:8080/hero?box=orange-box' },
    ] }));
    expect(names()).toEqual(['Source', 'Website', 'Live network', 'This computer']);
    fireEvent.click(screen.getByRole('link', { name: 'This computer' }));
    expect(api.open_url).toHaveBeenCalledWith('http://127.0.0.1:8080/hero?box=orange-box');
  });
});

describe('SharingPage: enrolment', () => {
  it('enrols with the code and a server from the disclosure, and shows the backend refusal', async () => {
    const { api } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    fireEvent.change(await screen.findByTestId('connector-invite-code'), { target: { value: ' INV-1 ' } });
    expect(screen.getByTestId('connector-server-options').tagName).toBe('DETAILS');
    fireEvent.change(screen.getByTestId('connector-server'), { target: { value: 'http://127.0.0.1:8080' } });
    fireEvent.click(screen.getByTestId('connector-enrol'));
    expect(api.start_connector_enrollment).toHaveBeenCalledWith('community-tokens', 'INV-1', 'http://127.0.0.1:8080');
    expect(await screen.findByTestId('connector-refusal')).toHaveTextContent('No picked model is being served');
  });

  it('says why a code is the wrong one before anything is sent', async () => {
    const { api } = installApi(status());
    const reason = 'This is an invite code. Enter it on the network’s page.';
    api.read_connector_enrollment_code.mockResolvedValue({ success: false, reason, server_refused: false, command: false, server: null });
    render(<SharingPage libraryModels={models} />);
    const field = await screen.findByTestId('connector-invite-code');
    fireEvent.change(field, { target: { value: 'WRONG-KIND' } });
    expect(await screen.findByTestId('connector-code-refused')).toHaveTextContent(reason);
    expect(field).toBeInvalid();
    expect(field).toHaveAccessibleDescription(reason);
    const enrol = screen.getByTestId('connector-enrol');
    expect(enrol).toBeDisabled();
    fireEvent.submit(enrol.closest('form') as HTMLFormElement);
    expect(api.start_connector_enrollment).not.toHaveBeenCalled();

    api.read_connector_enrollment_code.mockResolvedValue({ success: true, reason: null, server_refused: false, command: false, server: null });
    fireEvent.change(field, { target: { value: 'RIGHT-KIND' } });
    // The answer was for the other text.
    expect(screen.queryByTestId('connector-code-refused')).toBeNull();
    expect(enrol).toBeEnabled();
  });

  it('leaves the backend to refuse a command sent before its server was shown', async () => {
    const { api } = installApi(status());
    api.read_connector_enrollment_code.mockReturnValue(new Promise(() => undefined));
    api.start_connector_enrollment.mockResolvedValue({ success: false, reason: 'nothing was sent: this command enrols with https://other.example.org' });
    render(<SharingPage libraryModels={models} />);
    const field = await screen.findByTestId('connector-invite-code');
    fireEvent.change(field, { target: { value: 'install --server https://other.example.org EXAMPLE' } });
    fireEvent.submit(field.closest('form') as HTMLFormElement);
    // No server is passed that the user has not seen.
    expect(api.start_connector_enrollment).toHaveBeenCalledWith('community-tokens', 'install --server https://other.example.org EXAMPLE', undefined);
    expect(await screen.findByTestId('connector-refusal')).toHaveTextContent('nothing was sent');
    expect(field).toHaveValue('install --server https://other.example.org EXAMPLE');
  });

  it('marks the server, not the code, when the server is the wrong one, and waits until it is whole', async () => {
    const { api } = installApi(status());
    const reason = 'a server is an http or https address';
    render(<SharingPage libraryModels={models} />);
    const field = await screen.findByTestId('connector-invite-code');
    const server = screen.getByTestId('connector-server');
    fireEvent.change(field, { target: { value: 'EXAMPLE' } });
    await waitFor(() => expect(api.read_connector_enrollment_code).toHaveBeenCalledTimes(1));
    api.read_connector_enrollment_code.mockResolvedValue({ success: false, reason, server_refused: true, command: false, server: null });
    fireEvent.change(server, { target: { value: 'h' } });
    fireEvent.change(server, { target: { value: 'ht' } });
    expect(api.read_connector_enrollment_code).toHaveBeenCalledTimes(1);
    fireEvent.blur(server);
    expect(await screen.findByTestId('connector-server-refused')).toHaveTextContent(reason);
    expect(api.read_connector_enrollment_code).toHaveBeenLastCalledWith('community-tokens', 'EXAMPLE', 'ht');
    expect(server).toBeInvalid();
    expect(server).toHaveAccessibleDescription(reason);
    expect(field).toBeValid();
    expect(screen.queryByTestId('connector-code-refused')).toBeNull();
    expect(screen.getByTestId('connector-enrol')).toBeDisabled();
    // Another server is not judged by the answer for the last one.
    fireEvent.change(server, { target: { value: 'https://other.example' } });
    expect(screen.queryByTestId('connector-server-refused')).toBeNull();
    expect(screen.getByTestId('connector-enrol')).toBeEnabled();
  });

  it('takes a whole command, and shows the server it names before using it', async () => {
    const { api } = installApi(status());
    const server = 'https://other.example.org';
    api.read_connector_enrollment_code.mockResolvedValue({ success: true, reason: null, server_refused: false, command: true, server });
    render(<SharingPage libraryModels={models} />);
    const command = 'install --server https://other.example.org EXAMPLE';
    fireEvent.change(await screen.findByTestId('connector-invite-code'), { target: { value: command } });
    const note = await screen.findByTestId('connector-code-command');
    expect(note).toHaveTextContent('does not run it. It enrols with https://other.example.org');
    expect(api.start_connector_enrollment).not.toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('connector-enrol'));
    expect(api.start_connector_enrollment).toHaveBeenCalledWith('community-tokens', command, server);
  });

  it('shows the network’s steps as a numbered list, labels the field, and links to the page that issues the code', async () => {
    const { api } = installApi(status(), {
      enroll_url: ENROLL_URL,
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
    expect(link).toHaveAttribute('href', ENROLL_URL);
    fireEvent.click(link);
    await waitFor(() => expect(api.open_url).toHaveBeenCalledWith(ENROLL_URL));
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

  it('shows the backend’s reason when enrolment failed', async () => {
    installApi(status({ enrolment: { state: 'failed', reason: 'The code has expired.' } }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-enrol-failed')).toHaveTextContent('The code has expired.');
  });

  it('shows the confirmation code large with its expiry, sends it back to the tab that issued the code, and offers cancel', async () => {
    const { api } = installApi(status({
      enrolment: { state: 'enrolling' },
      state: { state: 'awaiting_confirmation', confirm_code: 'K7-42Q', expires_at: '2026-12-17T10:05:00Z' },
    }), { enroll_url: ENROLL_URL });
    render(<SharingPage libraryModels={models} />);
    const code = await screen.findByTestId('connector-confirm-code');
    expect(code).toHaveTextContent('K7-42Q');
    expect(code).toHaveClass('confirm-code');
    expect(screen.getByTestId('connector-confirm-expiry')).toHaveTextContent('Expires');
    // A new tab of the network's page cannot confirm: the enrolment lives in the tab that started it.
    const enrolling = screen.getByTestId('connector-enrolling');
    expect(enrolling).toHaveTextContent('in the browser tab where you got your code');
    expect(within(enrolling).queryByRole('link')).not.toBeInTheDocument();
    expect(screen.queryByTestId('connector-invite-code')).toBeNull();
    fireEvent.click(screen.getByTestId('connector-enrol-cancel'));
    expect(api.cancel_connector_enrollment).toHaveBeenCalledWith('community-tokens');
  });

  it('retries on the chosen server after a cancel and after a failure', async () => {
    const { api, push } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    const enrol = async (code: string) => {
      fireEvent.change(await screen.findByTestId('connector-invite-code'), { target: { value: code } });
      fireEvent.click(screen.getByTestId('connector-enrol'));
    };
    fireEvent.change(await screen.findByTestId('connector-server'), { target: { value: 'http://127.0.0.1:8080' } });
    await enrol('INV-1');
    push(status({ enrolment: { state: 'enrolling' }, state: { state: 'starting' } }));
    fireEvent.click(await screen.findByTestId('connector-enrol-cancel'));
    push(status());
    // The chosen server stays in view when the form comes back.
    expect(await screen.findByTestId('connector-server-options')).toHaveAttribute('open');
    expect(screen.getByTestId('connector-server')).toHaveValue('http://127.0.0.1:8080');
    await enrol('INV-2');
    push(status({ enrolment: { state: 'enrolling' }, state: { state: 'starting' } }));
    await screen.findByTestId('connector-enrolling');
    push(status({ enrolment: { state: 'failed', reason: 'The code has expired.' } }));
    await screen.findByTestId('connector-enrol-failed');
    await enrol('INV-3');
    expect(vi.mocked(api.start_connector_enrollment).mock.calls).toEqual([
      ['community-tokens', 'INV-1', 'http://127.0.0.1:8080'],
      ['community-tokens', 'INV-2', 'http://127.0.0.1:8080'],
      ['community-tokens', 'INV-3', 'http://127.0.0.1:8080'],
    ]);
  });

  it('says it is asking for a code before one arrives', async () => {
    installApi(status({ enrolment: { state: 'enrolling' }, state: { state: 'starting' } }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-enrolling')).toHaveTextContent('Asking Community Tokens for a code');
    expect(screen.queryByTestId('connector-confirm-code')).toBeNull();
  });

  it('asks for no code while an enrolment is being ended', async () => {
    installApi(status({ enrolment: { state: 'enrolling' }, state: { state: 'stopping', waiting_on: ['the connector to end'] } }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-enrolling')).toHaveTextContent('Ending the enrolment');
  });

  it('shows an enrolled box on one line with where its token lives, and warns that removal leaves it registered', async () => {
    const { api } = installApi(status({
      enrolment: {
        state: 'enrolled', box_name: 'orange-box', server: 'http://127.0.0.1:8080', enrolled_at: '2026-12-17T10:00:00Z',
        token: 'session', token_reason: 'The OS keychain is not reachable.',
      },
      links: [{ label: 'Website', url: 'http://127.0.0.1:8080/' }],
    }));
    render(<SharingPage libraryModels={models} />);
    const enrolled = await screen.findByTestId('connector-enrolled');
    expect(enrolled).toHaveTextContent('orange-box');
    expect(enrolled).toHaveTextContent('http://127.0.0.1:8080');
    expect(screen.getByTestId('connector-token-place')).toHaveTextContent('this session only');
    expect(screen.getByTestId('connector-token-place')).toHaveTextContent('The OS keychain is not reachable.');
    expect(screen.queryByTestId('connector-invite-code')).toBeNull();
    fireEvent.click(screen.getByTestId('connector-remove-enrolment'));
    expect(screen.getByTestId('connector-remove-warning')).toHaveTextContent('stays registered on Community Tokens');
    // On the gateway of the enrolment, which alone knows the box.
    fireEvent.click(screen.getByRole('link', { name: 'Remove it there too' }));
    expect(api.open_url).toHaveBeenCalledWith('http://127.0.0.1:8080/');
    fireEvent.click(screen.getByTestId('connector-remove-enrolment-confirm'));
    expect(api.remove_connector_enrollment).toHaveBeenCalledWith('community-tokens');
  });
});

describe('SharingPage: sharing and live status', () => {
  it('lists what must happen before sharing starts, without repeating it in the status line', async () => {
    installApi(status());
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-missing')).toHaveTextContent('This box is not enrolled yet.');
    expect(screen.getByTestId('connector-state')).toHaveTextContent(/^Off$/);
    expect(screen.queryByTestId('connector-state-reason')).toBeNull();
  });

  it('starts sharing from the header', async () => {
    const { api } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    fireEvent.click(await screen.findByTestId('connector-start'));
    expect(api.set_connector_sharing).toHaveBeenCalledWith('community-tokens', true, false);
  });

  it('shows an online connector: lit status, ring, shared aliases, calls in flight and this session’s calls', async () => {
    const base = status();
    installApi(status({
      state: { state: 'online' },
      in_flight: 2,
      policy: {
        ...base.policy,
        sharing: true,
        served_models: [
          { model_id: 'llm/qwen', shared_as: 'qwen', endpoints: ['chat'] },
          { model_id: 'llm/other', endpoints: ['chat'] },
        ],
        picked_cloud_models: [
          { model_id: 'openai:small', alias: 'small', offered: true, most_per_request: '0.01' },
          { model_id: 'openai:large', alias: 'large', offered: false, refusal: { code: 'budget_spent', reason: 'Spent.' } },
        ],
      },
      session: { calls: [{ endpoint: 'chat', outcome: 'ok', count: 5 }], refused_by_connector: [], tokens_in: 40, tokens_out: 90 },
      // The totals include the running session.
      totals: { calls: [{ endpoint: 'chat', outcome: 'ok', count: 8 }], refused_by_connector: [], tokens_in: 160, tokens_out: 540 },
    }));
    const { container } = render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-state')).toHaveTextContent('Online');
    expect(container.querySelector('.p-head .state i')).toHaveClass('on');
    expect(container.querySelector('.p-head .engine')).toHaveAttribute('data-state', 'running');
    // The network sees the alias, never the library id.
    expect(screen.getByTestId('connector-shared-served')).toHaveTextContent(/^qwen, small$/);
    expect(screen.getByTestId('connector-in-flight')).toHaveTextContent('2');
    const session = screen.getByTestId('connector-session');
    expect(session).toHaveTextContent('5');
    expect(session).toHaveTextContent('40 in / 90 out tokens');
    expect(screen.getByRole('button', { name: 'Call details' })).toHaveAccessibleDescription('chat ok: 5');
    const totals = screen.getByTestId('connector-totals');
    expect(totals).toHaveTextContent('8');
    expect(totals).toHaveTextContent('160 in / 540 out tokens');
    expect(screen.getByRole('button', { name: 'Call details since enrolment' })).toHaveAccessibleDescription('chat ok: 8');
    expect(screen.getByTestId('connector-stop')).toBeInTheDocument();
    expect(screen.queryByTestId('connector-start')).toBeNull();
    expect(screen.queryByTestId('connector-missing')).toBeNull();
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
    expect(screen.getByTestId('connector-stop')).toBeDisabled();
  });

  it('can be stopped while another change runs', async () => {
    const base = status();
    const { api } = installApi(status({ policy: { ...base.policy, sharing: true }, state: { state: 'online' } }));
    api.set_connector_policy.mockImplementation(() => new Promise(() => undefined));
    render(<SharingPage libraryModels={models} />);
    fireEvent.click(await screen.findByTestId('connector-model-llm/other'));
    expect(screen.getByTestId('connector-alias-llm/qwen')).toBeDisabled();
    fireEvent.click(screen.getByTestId('connector-stop'));
    fireEvent.click(screen.getByTestId('connector-stop-now'));
    expect(api.set_connector_sharing.mock.calls).toEqual([
      ['community-tokens', false, false], ['community-tokens', false, true],
    ]);
  });

  it('shows a stopped connector with the backend’s reason and offers to start again', async () => {
    installApi(status({ state: { state: 'stopped', reason: 'You stopped sharing.', complete: true } }));
    const { container } = render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-state')).toHaveTextContent('Stopped');
    expect(screen.getByTestId('connector-state-reason')).toHaveTextContent('You stopped sharing.');
    expect(container.querySelector('.p-head .engine')).toHaveAttribute('data-state', 'stopped');
    expect(screen.getByTestId('connector-start')).toBeInTheDocument();
  });

  it('shows a failed connector with its reason, the error ring and the last error', async () => {
    installApi(status({
      state: { state: 'failed', reason: 'ct-agent exited with status 2.' },
      last_error: { code: 'box_disabled', message: 'gateway refused the box token', time: '2026-12-17T10:00:00Z' },
    }));
    const { container } = render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-state')).toHaveTextContent('Failed');
    expect(screen.getByTestId('connector-state-reason')).toHaveTextContent('ct-agent exited with status 2.');
    expect(container.querySelector('.p-head .engine')).toHaveAttribute('data-state', 'error');
    expect(screen.getByTestId('connector-last-error')).toHaveTextContent('gateway refused the box token');
    expect(screen.getByTestId('connector-last-error-code')).toHaveTextContent('box_disabled');
  });

  it('shows what the network says, and where to update', async () => {
    const said = { message: 'ct-agent 3 is available', code: 'update_available', about_update: true, time: '2026-12-17T10:00:00Z' };
    const { push } = installApi(status({ network_notice: said }));
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-notice')).toHaveTextContent(/ct-agent 3 is available.*update it on this page/);
    push(status({ network_notice: { ...said, code: undefined, message: 'Maintenance tonight', about_update: false } }));
    expect(screen.getByTestId('connector-notice')).toHaveTextContent(/Maintenance tonight$/);
    push(status());
    expect(screen.queryByTestId('connector-notice')).not.toBeInTheDocument();
  });

  it('shows status reasons live: owner active, no served models and reconnecting', async () => {
    const { push } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    await screen.findByTestId('connector-state');
    push(status({ state: { state: 'paused', reason: 'owner_active' } }));
    expect(screen.getByTestId('connector-state')).toHaveTextContent('You are using this machine');
    push(status({ state: { state: 'online' }, shared_models_reason: 'No picked model is being served now.' }));
    expect(screen.getByTestId('connector-shared-models-reason')).toHaveTextContent('No picked model is being served now.');
    push(status({ state: { state: 'reconnecting', retry_in_ms: 4000 } }));
    expect(screen.getByTestId('connector-state')).toHaveTextContent('Next try in 4 s');
    // The backend's reason shows before the next try.
    push(status({ state: { state: 'reconnecting', retry_in_ms: 1000, reason: 'box switched off by the gateway steward' } }));
    expect(screen.getByTestId('connector-state-reason')).toHaveTextContent('box switched off by the gateway steward. Next try in 1 s');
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
});

describe('SharingPage: models and network options', () => {
  it('picks models, shows served state, and sends policy changes to the backend', async () => {
    const { api } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    expect(await screen.findByTestId('connector-model-served-llm/qwen')).toHaveTextContent('Not served');
    fireEvent.click(screen.getByTestId('connector-model-llm/other'));
    expect(api.set_connector_policy).toHaveBeenLastCalledWith({
      connector_id: 'community-tokens',
      picked_models: [{ model_id: 'llm/qwen', alias: 'qwen' }, { model_id: 'llm/other' }],
    });
    const alias = screen.getByTestId('connector-alias-llm/qwen');
    await waitFor(() => expect(alias).toBeEnabled());
    fireEvent.change(alias, { target: { value: 'qwen-small' } });
    fireEvent.blur(alias);
    await waitFor(() => expect(api.set_connector_policy).toHaveBeenLastCalledWith({
      connector_id: 'community-tokens',
      picked_models: [{ model_id: 'llm/qwen', alias: 'qwen-small' }],
    }));
  });

  it('marks a served pick as served', async () => {
    const base = status();
    installApi(status({ policy: { ...base.policy, picked_models: [{ model_id: 'llm/qwen', alias: 'qwen', served: true }] } }));
    render(<SharingPage libraryModels={models} />);
    const served = await screen.findByTestId('connector-model-served-llm/qwen');
    expect(served).toHaveTextContent(/^Served$/);
    expect(served).toHaveClass('on');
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

  it('renders backend eligibility and reasons for request kinds as switches, without deciding them', async () => {
    const base = status();
    // The backend says videos is ineligible even though it is in the allowed list.
    const { api } = installApi(status({ policy: { ...base.policy, allowed_endpoints: ['chat', 'videos'] } }));
    render(<SharingPage libraryModels={models} />);
    const videos = await screen.findByRole('switch', { name: /Video/ });
    expect(videos).toBe(screen.getByTestId('connector-endpoint-videos'));
    expect(videos).toBeDisabled();
    expect(videos).toHaveAttribute('aria-checked', 'false');
    expect(screen.getByTestId('connector-endpoint-videos-reason')).toHaveTextContent('owner decided not to share video');
    const chat = screen.getByRole('switch', { name: 'Chat' });
    expect(chat).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(chat);
    expect(api.set_connector_policy).toHaveBeenLastCalledWith({ connector_id: 'community-tokens', allowed_endpoints: ['videos'] });
  });

  it('shows the slots the backend works out against the manifest maximum, and sends switch changes', async () => {
    const base = status();
    const { api, push } = installApi(status());
    render(<SharingPage libraryModels={models} />);
    // No model shared now: the backend sends no slots.
    expect(await screen.findByTestId('connector-slots')).toHaveTextContent('– of 2');
    push(status({ policy: { ...base.policy, slots: 2 } }));
    expect(screen.getByTestId('connector-slots')).toHaveTextContent('2 of 2');
    expect(screen.getByTestId('connector-allow-tools')).toHaveAttribute('aria-checked', 'false');
    expect(screen.getByTestId('connector-vouched-only')).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(screen.getByRole('switch', { name: 'Tool calls' }));
    await waitFor(() => expect(api.set_connector_policy).toHaveBeenLastCalledWith({ connector_id: 'community-tokens', allow_tools: true }));
  });
});
