import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { GitHubTokenDialog } from './GitHubTokenDialog';

const { getStatusMock, setTokenMock, clearTokenMock } = vi.hoisted(() => ({
  getStatusMock: vi.fn(),
  setTokenMock: vi.fn(),
  clearTokenMock: vi.fn(),
}));

vi.mock('../api/adapter', () => ({
  api: {
    get_github_token_status: getStatusMock,
    set_github_token: setTokenMock,
    clear_github_token: clearTokenMock,
  },
  isAPIAvailable: () => true,
}));

const anonymous = {
  success: true,
  token_source: null,
  saved_token: false,
  token_store: { status: 'available' },
};

describe('GitHubTokenDialog', () => {
  beforeEach(() => {
    getStatusMock.mockReset();
    setTokenMock.mockReset();
    clearTokenMock.mockReset();
    getStatusMock.mockResolvedValue(anonymous);
    setTokenMock.mockResolvedValue({ success: true });
    clearTokenMock.mockResolvedValue({ success: true });
  });

  it('saves a token, clears the field and shows the status the backend reports', async () => {
    render(<GitHubTokenDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText(/No token\./)).toBeInTheDocument();
    getStatusMock.mockResolvedValue({ ...anonymous, token_source: 'pumas_keychain', saved_token: true });

    fireEvent.change(screen.getByLabelText('Token'), { target: { value: '  ghp_example  ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Token' }));

    await waitFor(() => expect(setTokenMock).toHaveBeenCalledWith('ghp_example'));
    expect(await screen.findByText('Using the token saved in the OS keychain.')).toBeInTheDocument();
    expect(screen.getByLabelText('Replace saved token')).toHaveValue('');
  });

  it('removes a saved token through the backend', async () => {
    getStatusMock.mockResolvedValue({ ...anonymous, token_source: 'pumas_keychain', saved_token: true });
    render(<GitHubTokenDialog isOpen onClose={() => undefined} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Remove saved token' }));
    await waitFor(() => expect(clearTokenMock).toHaveBeenCalledTimes(1));
  });

  it('says the environment variable wins over a saved token', async () => {
    getStatusMock.mockResolvedValue({ ...anonymous, token_source: 'env_var', saved_token: true });
    render(<GitHubTokenDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText(/Using PUMAS_GITHUB_TOKEN\. The saved token is kept but not used/))
      .toBeInTheDocument();
  });

  it('says an unusable environment variable leaves requests anonymous', async () => {
    getStatusMock.mockResolvedValue({ ...anonymous, token_source: 'env_var_unusable', saved_token: true });
    render(<GitHubTokenDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText(/PUMAS_GITHUB_TOKEN is set but is not a single word/)).toBeInTheDocument();
  });

  it('says why a token cannot be saved and does not offer to save it', async () => {
    getStatusMock.mockResolvedValue({
      ...anonymous,
      token_store: { status: 'unavailable', reason: 'no OS keychain is available on this host' },
    });
    render(<GitHubTokenDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText(/A token cannot be saved: no OS keychain is available/)).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('Token'), { target: { value: 'ghp_example' } });
    expect(screen.getByRole('button', { name: 'Save Token' })).toBeDisabled();
  });

  it('shows the refusal the backend gives', async () => {
    setTokenMock.mockRejectedValue(new Error('the OS keychain refused access (it may be locked)'));
    render(<GitHubTokenDialog isOpen onClose={() => undefined} />);
    await screen.findByText(/No token\./);
    fireEvent.change(screen.getByLabelText('Token'), { target: { value: 'ghp_example' } });
    fireEvent.click(screen.getByRole('button', { name: 'Save Token' }));
    expect(await screen.findByText('the OS keychain refused access (it may be locked)')).toBeInTheDocument();
  });
});
