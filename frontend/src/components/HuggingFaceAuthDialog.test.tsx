import { useState } from 'react';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { HuggingFaceAuthDialog } from './HuggingFaceAuthDialog';

const { getAuthStatusMock, clearTokenMock } = vi.hoisted(() => ({
  getAuthStatusMock: vi.fn(),
  clearTokenMock: vi.fn(),
}));

vi.mock('../api/adapter', () => ({
  api: {
    get_hf_auth_status: getAuthStatusMock,
    clear_hf_token: clearTokenMock,
  },
  isAPIAvailable: () => true,
}));

function AuthDialogHarness() {
  const [isOpen, setIsOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setIsOpen(true)}>Open authentication</button>
      <HuggingFaceAuthDialog isOpen={isOpen} onClose={() => setIsOpen(false)} />
    </>
  );
}

describe('HuggingFaceAuthDialog', () => {
  beforeEach(() => {
    getAuthStatusMock.mockReset();
    clearTokenMock.mockReset();
    getAuthStatusMock.mockResolvedValue({
      authenticated: false,
      success: true,
    });
  });

  it('names the modal, focuses its token field, and restores its opener on Escape', async () => {
    render(<AuthDialogHarness />);
    const trigger = screen.getByRole('button', { name: 'Open authentication' });
    trigger.focus();
    fireEvent.click(trigger);

    expect(
      await screen.findByRole('dialog', { name: 'HuggingFace Authentication' })
    ).toBeInTheDocument();
    expect(
      screen.getByRole('button', { name: 'Close HuggingFace authentication' })
    ).toBeInTheDocument();
    await waitFor(() => expect(screen.getByLabelText('Access Token')).toHaveFocus());

    fireEvent.keyDown(document, { key: 'Escape' });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'HuggingFace Authentication' }))
        .not.toBeInTheDocument();
    });
    expect(trigger).toHaveFocus();
  });

  it('retains backdrop dismissal through the modal Interface', async () => {
    render(<AuthDialogHarness />);
    fireEvent.click(screen.getByRole('button', { name: 'Open authentication' }));
    const dialog = await screen.findByRole('dialog', { name: 'HuggingFace Authentication' });
    const backdrop = dialog.parentElement?.querySelector<HTMLElement>('[data-modal-backdrop]');
    if (!backdrop) {
      throw new TypeError('Expected authentication dialog backdrop');
    }

    fireEvent.mouseDown(backdrop);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'HuggingFace Authentication' }))
        .not.toBeInTheDocument();
    });
  });

  it('says why a token cannot be saved and does not offer to save it', async () => {
    getAuthStatusMock.mockResolvedValue({
      success: true,
      authenticated: false,
      username: null,
      token_source: null,
      token_store: { status: 'unavailable', reason: 'no OS keychain is available on this host' },
      legacy_token_file: null,
    });
    render(<HuggingFaceAuthDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText(/A token cannot be saved: no OS keychain is available/))
      .toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('Access Token'), { target: { value: 'hf_example' } });
    expect(screen.getByRole('button', { name: 'Save Token' })).toBeDisabled();
  });

  it('reports a plain-text token file that could not be migrated', async () => {
    getAuthStatusMock.mockResolvedValue({
      success: true,
      authenticated: true,
      username: 'example-user',
      token_source: 'pumas_config',
      token_store: { status: 'unavailable', reason: 'no OS keychain' },
      legacy_token_file: { path: '/home/example/.config/pumas/hf_token', reason: 'it could not be moved' },
      pumas_token_saved: true,
    });
    render(<HuggingFaceAuthDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByRole('status')).toHaveTextContent(
      'A plain-text token from an earlier Pumas is still at /home/example/.config/pumas/hf_token: it could not be moved.'
    );
    expect(screen.getByText('Token from a plain-text file from an earlier Pumas')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Sign Out' })).toBeInTheDocument();
  });

  it('offers no sign-out for a token Pumas does not keep', async () => {
    getAuthStatusMock.mockResolvedValue({
      success: true,
      authenticated: true,
      username: 'example-user',
      token_source: 'env_var',
      token_store: { status: 'available' },
      legacy_token_file: null,
      pumas_token_saved: false,
    });
    render(<HuggingFaceAuthDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText('Token from the HF_TOKEN environment variable')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Sign Out' })).not.toBeInTheDocument();
  });

  it('says when the keychain could not be checked for a token Pumas keeps', async () => {
    getAuthStatusMock.mockResolvedValue({
      success: true,
      authenticated: true,
      username: 'example-user',
      token_source: 'env_var',
      token_store: { status: 'unavailable', reason: 'the OS keychain refused access (it may be locked)' },
      legacy_token_file: null,
      pumas_token_saved: false,
    });
    render(<HuggingFaceAuthDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText(/Pumas could not check the OS keychain for a saved token/))
      .toHaveTextContent('it may be locked');
    expect(screen.queryByText(/Pumas does not keep this token/)).not.toBeInTheDocument();
  });

  it('offers to remove a saved token Hugging Face does not accept', async () => {
    getAuthStatusMock.mockResolvedValue({
      success: true,
      authenticated: false,
      username: null,
      token_source: null,
      token_store: { status: 'available' },
      legacy_token_file: null,
      pumas_token_saved: true,
    });
    render(<HuggingFaceAuthDialog isOpen onClose={() => undefined} />);
    expect(await screen.findByText('Pumas keeps a saved token that is not in use or was not accepted. Remove it to sign out.'))
      .toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Remove saved token' })).toBeInTheDocument();
  });

  it('shows the state the backend reports after a sign-out that failed part way', async () => {
    getAuthStatusMock.mockResolvedValueOnce({
      success: true,
      authenticated: true,
      username: 'example-user',
      token_source: 'pumas_config',
      token_store: { status: 'available' },
      legacy_token_file: null,
      pumas_token_saved: true,
    });
    getAuthStatusMock.mockResolvedValue({
      success: true,
      authenticated: false,
      username: null,
      token_source: null,
      token_store: { status: 'available' },
      legacy_token_file: null,
      pumas_token_saved: false,
    });
    clearTokenMock.mockResolvedValue({
      success: false,
      error: 'the OS keychain could not be reached',
    });
    render(<HuggingFaceAuthDialog isOpen onClose={() => undefined} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Sign Out' }));
    expect(await screen.findByText('the OS keychain could not be reached')).toBeInTheDocument();
    expect(screen.getByText(/Not authenticated/)).toBeInTheDocument();
    expect(getAuthStatusMock).toHaveBeenCalledTimes(2);
  });
});
