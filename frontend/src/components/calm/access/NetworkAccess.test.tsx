import { act, cleanup, render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { NetworkEndpointStatus } from '../../../types/api-access';
import { NetworkAccess } from './NetworkAccess';

const BRIDGE = {
  interface: 'docker0', address: '172.17.0.1', reach: 'containers' as const,
  who_can_connect: 'Containers on this computer.', plain_http_refusal: null,
};
const LAN = {
  interface: 'eth0', address: '192.168.1.2', reach: 'local_network' as const,
  who_can_connect: 'Devices on your network.', plain_http_refusal: 'Other devices could read it.',
};

const CERTIFICATE = {
  source: 'pumas' as const, fingerprint_sha256: 'AB:CD', pem: 'PEM TEXT', expires_at: '2028-12-24T00:00:00+00:00',
  hosts: ['192.168.1.2'], problem: null,
};

function off(overrides: Partial<NetworkEndpointStatus> = {}): NetworkEndpointStatus {
  return {
    enabled: false, listening: false, problem: null, set_by_flags: false, settings: null, base_url: null,
    addresses: [BRIDGE, LAN], certificate: null, encryption_unavailable: null, firewall: null, examples: [],
    ...overrides,
  };
}

function on(overrides: Partial<NetworkEndpointStatus> = {}): NetworkEndpointStatus {
  return off({
    enabled: true, listening: true,
    settings: { interface: 'eth0', address: '192.168.1.2', port: 9400, encryption: 'tls', host_names: ['desk.local'] },
    base_url: 'https://192.168.1.2:9400/v1',
    certificate: CERTIFICATE,
    firewall: { note: 'Pumas does not change your firewall.', check: 'Look at ufw.' },
    examples: [{ title: 'Start a Docker container', command: 'docker run \\\n  your-image' }],
    ...overrides,
  });
}

function open(status: NetworkEndpointStatus, answer = { success: true, reason: null as string | null, status }) {
  const api = {
    get_network_endpoint: vi.fn(() => Promise.resolve({ success: true, reason: null, status })),
    set_network_endpoint: vi.fn(() => Promise.resolve(answer)),
    create_network_certificate: vi.fn(() => Promise.resolve(answer)),
    use_network_certificate: vi.fn(() => Promise.resolve(answer)),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  const onCopy = vi.fn();
  render(<NetworkAccess onCopy={onCopy} />);
  return { api, onCopy, user: userEvent.setup() };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

const onSwitch = () => screen.findByRole('switch', { name: /Answer apps on the network/ });

describe('NetworkAccess', () => {
  it('asks for the address and port first, with nothing chosen', async () => {
    const { api, user } = open(off(), { success: true, reason: null, status: on() });
    await user.click(await onSwitch());
    expect(api.set_network_endpoint).not.toHaveBeenCalled();
    const form = within(screen.getByRole('form', { name: 'Network access' }));
    expect(form.getByLabelText('Address')).toHaveValue('');
    expect(form.getByRole('button', { name: 'Turn on' })).toBeDisabled();
    await user.selectOptions(form.getByLabelText('Address'), 'eth0 192.168.1.2');
    expect(screen.getByTestId('access-network-reach')).toHaveTextContent('Devices on your network.');
    await user.type(form.getByLabelText('Port'), '9400');
    await user.type(form.getByLabelText(/Other names/), 'desk.local, desk');
    await user.click(form.getByRole('button', { name: 'Turn on' }));
    expect(api.set_network_endpoint).toHaveBeenCalledWith({
      enabled: true,
      settings: { interface: 'eth0', address: '192.168.1.2', port: 9400, encryption: 'tls', host_names: ['desk.local', 'desk'] },
    });
    expect(await screen.findByText('https://192.168.1.2:9400/v1')).toBeInTheDocument();
    expect(screen.queryByRole('form')).not.toBeInTheDocument();
  });

  it('offers plain HTTP only where the backend accepts it', async () => {
    const { api, user } = open(off());
    await user.click(await onSwitch());
    await user.selectOptions(screen.getByLabelText('Address'), 'docker0 172.17.0.1');
    await user.selectOptions(screen.getByLabelText('Encryption'), 'none');
    await user.type(screen.getByLabelText('Port'), '9400');
    await user.selectOptions(screen.getByLabelText('Address'), 'eth0 192.168.1.2');
    expect(screen.getByLabelText('Encryption')).toBeDisabled();
    expect(screen.getByLabelText('Encryption')).toHaveValue('tls');
    await user.selectOptions(screen.getByLabelText('Address'), 'docker0 172.17.0.1');
    await user.click(screen.getByRole('button', { name: 'Turn on' }));
    expect(api.set_network_endpoint).toHaveBeenCalledWith({
      enabled: true,
      settings: { interface: 'docker0', address: '172.17.0.1', port: 9400, encryption: 'none', host_names: [] },
    });
  });

  it('keeps the form and shows the backend’s reason when it refuses', async () => {
    const { user } = open(on(), { success: false, reason: 'Port 9400 is in use.', status: on() });
    await user.click(await screen.findByRole('button', { name: 'Change' }));
    expect(screen.getByLabelText(/Other names/)).toHaveValue('desk.local');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Port 9400 is in use.');
    expect(screen.getByRole('form', { name: 'Network access' })).toBeInTheDocument();
  });

  it('shows how to connect, and copies the command as it is', async () => {
    const { api, onCopy, user } = open(on());
    expect(await screen.findByText('AB:CD')).toBeInTheDocument();
    expect(screen.getByText('Devices on your network.', { exact: false })).toBeInTheDocument();
    await user.click(screen.getByText('Connect an app'));
    await user.click(screen.getByRole('button', { name: 'Copy: Start a Docker container' }));
    expect(onCopy).toHaveBeenCalledWith('docker run \\\n  your-image', 'Command');
    await user.click(screen.getByText('Certificate', { exact: false, selector: 'summary' }));
    await user.click(screen.getByRole('button', { name: 'Copy the certificate' }));
    expect(onCopy).toHaveBeenCalledWith('PEM TEXT', 'Certificate');
    await user.click(await onSwitch());
    expect(api.set_network_endpoint).toHaveBeenCalledWith({ enabled: false });
  });

  it('replaces the certificate only after a warning', async () => {
    const { api, user } = open(on());
    await user.click(await screen.findByText('Certificate', { exact: false, selector: 'summary' }));
    await user.click(screen.getByRole('button', { name: 'Make a new one' }));
    expect(api.create_network_certificate).not.toHaveBeenCalled();
    const dialog = within(await screen.findByRole('alertdialog'));
    await user.click(dialog.getByRole('button', { name: 'Make a new one' }));
    expect(api.create_network_certificate).toHaveBeenCalled();
    await user.click(await screen.findByRole('button', { name: 'Use your own' }));
    await user.type(screen.getByLabelText('Certificate (PEM)'), 'CERT');
    await user.type(screen.getByLabelText('Private key (PEM)'), 'KEY');
    await user.click(screen.getByRole('button', { name: 'Use it' }));
    expect(api.use_network_certificate).toHaveBeenCalledWith({ certificate_pem: 'CERT', private_key_pem: 'KEY' });
  });

  it('replaces a certificate that has ended while access is off', async () => {
    const ended = on({ enabled: false, listening: false, base_url: null });
    const { api, user } = open({ ...ended, certificate: { ...CERTIFICATE, problem: 'This certificate has expired.' } });
    expect(await screen.findByRole('alert')).toHaveTextContent('has expired');
    await user.click(screen.getByRole('button', { name: 'Make a new one' }));
    await user.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Make a new one' }));
    expect(api.create_network_certificate).toHaveBeenCalled();
    expect(screen.queryByText('Connect an app')).not.toBeInTheDocument();
  });

  it('turns off at once while another change runs, and shows the later answer', async () => {
    const { api, user } = open(on());
    let made = (_answer: { success: boolean; reason: string | null; status: NetworkEndpointStatus }) => {};
    api.create_network_certificate.mockReturnValue(new Promise((resolve) => { made = resolve; }));
    await user.click(await screen.findByText('Certificate', { exact: false, selector: 'summary' }));
    await user.click(screen.getByRole('button', { name: 'Make a new one' }));
    await user.click(within(await screen.findByRole('alertdialog')).getByRole('button', { name: 'Make a new one' }));
    api.set_network_endpoint.mockResolvedValue({ success: true, reason: null, status: off() });
    await user.click(await onSwitch());
    expect(api.set_network_endpoint).toHaveBeenCalledWith({ enabled: false });
    expect(await onSwitch()).not.toBeChecked();
    await act(async () => made({ success: false, reason: 'turned off meanwhile', status: on() }));
    expect(await onSwitch()).not.toBeChecked();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('takes back turning on while it runs', async () => {
    const { api, user } = open(on({ enabled: false, listening: false, base_url: null }));
    api.set_network_endpoint.mockReturnValueOnce(new Promise(() => {}));
    await user.click(await onSwitch());
    expect(await onSwitch()).toBeChecked();
    api.set_network_endpoint.mockResolvedValue({ success: true, reason: null, status: off() });
    await user.click(await onSwitch());
    expect(api.set_network_endpoint).toHaveBeenLastCalledWith({ enabled: false });
    expect(await onSwitch()).not.toBeChecked();
  });

  it('shows the last click until its own answer comes', async () => {
    const isOff = on({ enabled: false, listening: false, base_url: null });
    const { api, user } = open(isOff);
    const answers: ((status: NetworkEndpointStatus) => void)[] = [];
    api.set_network_endpoint.mockImplementation(() => new Promise((resolve) => {
      answers.push((status) => resolve({ success: true, reason: null, status }));
    }));
    for (let click = 0; click < 3; click += 1) await user.click(await onSwitch());
    expect(api.set_network_endpoint.mock.calls).toEqual([[{ enabled: true }], [{ enabled: false }], [{ enabled: true }]]);
    await act(async () => answers[0]?.(on()));
    await act(async () => answers[1]?.(isOff));
    expect(await onSwitch()).toBeChecked();
    await act(async () => answers[2]?.(isOff));
    expect(await onSwitch()).not.toBeChecked();
  });

  it('shows the switch as off again when turning on is refused', async () => {
    const status = on({ enabled: false, listening: false, base_url: null });
    const { user } = open(status, { success: false, reason: 'No keychain.', status });
    await user.click(await onSwitch());
    expect(await screen.findByRole('alert')).toHaveTextContent('No keychain.');
    expect(await onSwitch()).not.toBeChecked();
  });

  it('takes your own certificate before the first use', async () => {
    const { api, user } = open(off(), { success: true, reason: null, status: off({ certificate: CERTIFICATE }) });
    await user.click(await screen.findByText('Certificate', { exact: false, selector: 'summary' }));
    expect(screen.queryByRole('button', { name: 'Make a new one' })).not.toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Use your own' }));
    await user.type(screen.getByLabelText('Certificate (PEM)'), 'CERT');
    await user.type(screen.getByLabelText('Private key (PEM)'), 'KEY');
    await user.click(screen.getByRole('button', { name: 'Use it' }));
    expect(api.use_network_certificate).toHaveBeenCalledWith({ certificate_pem: 'CERT', private_key_pem: 'KEY' });
    // Pumas can make one only once it has an address.
    expect(await screen.findByRole('button', { name: 'Copy the certificate' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Make a new one' })).not.toBeInTheDocument();
  });

  it('looks again by itself, and stops when it is closed', async () => {
    vi.useFakeTimers();
    try {
      const { api } = open(on());
      await act(() => vi.advanceTimersByTimeAsync(0));
      expect(screen.queryByRole('alert')).not.toBeInTheDocument();
      api.get_network_endpoint.mockResolvedValue({
        success: true, reason: null, status: on({ listening: false, problem: 'This address is gone.' }),
      });
      await act(() => vi.advanceTimersByTimeAsync(10_000));
      expect(screen.getByRole('alert')).toHaveTextContent('This address is gone.');
      cleanup();
      const calls = api.get_network_endpoint.mock.calls.length;
      await vi.advanceTimersByTimeAsync(30_000);
      expect(api.get_network_endpoint).toHaveBeenCalledTimes(calls);
    } finally {
      vi.useRealTimers();
    }
  });

  it('shows why it does not listen, and leaves what the command line set', async () => {
    open(on({ listening: false, problem: 'This computer has no address 192.168.1.2 now.', set_by_flags: true }));
    expect(await screen.findByRole('alert')).toHaveTextContent('has no address');
    expect(await onSwitch()).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Change' })).not.toBeInTheDocument();
  });
});
