import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { AccessGrant, AccessPolicyResponse } from '../../../types/api-access';
import type { ModelInfo } from '../../../types/apps';
import { AccessPage } from './AccessPage';

const LAPTOP = 'endpoint_key:k1';
const VALUE = 'pumas_k1_secret';

function grant(id: string, principal: string, selector: AccessGrant['selector'], more: Partial<AccessGrant> = {}): AccessGrant {
  return { id, principal, selector, operations: null, alias: null, created_at: '2026-12-25T10:00:00Z', built_in: false, ...more };
}

function policy(overrides: Partial<AccessPolicyResponse> = {}): AccessPolicyResponse {
  return {
    success: true,
    principals: [
      { principal: 'owner', name: 'Owner', shares_by_name: false },
      { principal: LAPTOP, name: 'Laptop', shares_by_name: false },
      { principal: 'plugin:community-tokens', name: 'Community Tokens', shares_by_name: true },
    ],
    grants: [
      grant('owner-local', 'owner', { kind: 'all_local' }, { built_in: true, created_at: null }),
      grant('g1', LAPTOP, { kind: 'model', model: 'llm/qwen' }, { operations: ['chat_generation'] }),
      grant('g2', LAPTOP, { kind: 'model', model: 'llm/deleted' }),
      grant('g3', 'plugin:community-tokens', { kind: 'model', model: 'llm/qwen' }, { alias: 'my-qwen' }),
    ],
    keys: [
      { id: 'k1', label: 'Laptop', user: 'Sam', created_at: '2026-12-25T10:00:00Z' },
      { id: 'k0', label: 'Old phone', created_at: '2026-12-01T10:00:00Z', revoked_at: '2026-12-20T10:00:00Z' },
    ],
    require_endpoint_key: false,
    operations: ['chat_generation', 'text_embedding'],
    unavailable_reason: null,
    ...overrides,
  };
}

const models = [
  { id: 'llm/qwen', name: 'Qwen', category: 'llm' },
  { id: 'llm/other', name: 'Other', category: 'llm' },
] as ModelInfo[];

function open(answer: AccessPolicyResponse = policy(), overrides: Record<string, unknown> = {}) {
  const ok = vi.fn(() => Promise.resolve({ success: true }));
  const api = {
    get_access_policy: vi.fn(() => Promise.resolve(answer)),
    set_access_grant: ok,
    remove_access_grant: vi.fn(() => Promise.resolve({ success: true })),
    set_access_settings: vi.fn(() => Promise.resolve({ success: true })),
    create_endpoint_key: vi.fn(() => Promise.resolve({ success: true, key: answer.keys[0], value: VALUE })),
    rotate_endpoint_key: vi.fn(() => Promise.resolve({ success: true, key: answer.keys[0], value: VALUE })),
    revoke_endpoint_key: vi.fn(() => Promise.resolve({ success: true })),
    ...overrides,
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  const onCopy = vi.fn();
  const onShowSharing = vi.fn();
  render(<AccessPage libraryModels={models} onCopy={onCopy} onShowSharing={onShowSharing} />);
  return { api, onCopy, onShowSharing, user: userEvent.setup() };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

const row = (name: string) => screen.findByRole('listitem', { name });

describe('AccessPage', () => {
  it('shows what each principal is granted, by model name', async () => {
    open();
    expect(await row('Owner')).toHaveTextContent('All local models');
    const laptop = await row('Laptop');
    expect(laptop).toHaveTextContent('Sam');
    expect(laptop).toHaveTextContent('QwenChat generation');
    // A grant outlives its model, which then goes by its id.
    expect(laptop).toHaveTextContent('llm/deleted');
    expect(await row('Community Tokens')).toHaveTextContent('Qwenas my-qwen');
    // The built-in grant and a connector's picks are not taken back here.
    expect(screen.getAllByRole('button', { name: /^Take back/ })).toHaveLength(2);
    expect(screen.getByText('Old phone')).toBeInTheDocument();
  });

  it('sends a connector’s choices to the Sharing page', async () => {
    const { onShowSharing, user } = open();
    await user.click(within(await row('Community Tokens')).getByRole('button', { name: 'Choose in Sharing' }));
    expect(onShowSharing).toHaveBeenCalled();
  });

  it('grants a model for chosen uses, and takes a grant back', async () => {
    const { api, user } = open();
    const laptop = await row('Laptop');
    await user.click(within(laptop).getByRole('button', { name: 'Let Laptop use a model' }));
    await user.selectOptions(within(laptop).getByLabelText('Model'), 'Other');
    await user.selectOptions(within(laptop).getByLabelText('For'), 'Only some uses');
    // No use chosen would grant nothing.
    expect(within(laptop).getByRole('button', { name: 'Allow' })).toBeDisabled();
    await user.click(within(laptop).getByRole('checkbox', { name: 'Text embedding' }));
    await user.click(within(laptop).getByRole('button', { name: 'Allow' }));
    expect(api.set_access_grant).toHaveBeenCalledWith({
      principal: LAPTOP,
      selector: { kind: 'model', model: 'llm/other' },
      operations: ['text_embedding'],
    });
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Allow' })).toBeNull());
    // Focus is where the form was opened from.
    await waitFor(() => expect(within(laptop).getByRole('button', { name: 'Let Laptop use a model' })).toHaveFocus());

    await user.click(within(laptop).getByRole('button', { name: 'Take back Qwen' }));
    expect(api.remove_access_grant).toHaveBeenCalledWith('g1');
    // The policy shown is always the backend's: it is read after each change.
    await waitFor(() => expect(api.get_access_policy).toHaveBeenCalledTimes(3));
    // The button that had focus goes away with its grant.
    await waitFor(() => expect(within(laptop).getByRole('list', { name: 'What Laptop may use' })).toHaveFocus());
  });

  it('changes a grant from the uses it has', async () => {
    const { api, user } = open();
    const laptop = await row('Laptop');
    await user.click(within(laptop).getByRole('button', { name: 'Let Laptop use a model' }));
    await user.selectOptions(within(laptop).getByLabelText('Model'), 'Qwen');
    expect(within(laptop).getByRole('checkbox', { name: 'Chat generation' })).toBeChecked();
    await user.click(within(laptop).getByRole('checkbox', { name: 'Text embedding' }));
    await user.click(within(laptop).getByRole('button', { name: 'Change' }));
    expect(api.set_access_grant).toHaveBeenCalledWith({
      principal: LAPTOP,
      selector: { kind: 'model', model: 'llm/qwen' },
      operations: ['chat_generation', 'text_embedding'],
    });
  });

  it('shows every use of a grant to change, and none of it for another model', async () => {
    const { user } = open(policy({
      grants: [grant('g1', LAPTOP, { kind: 'model', model: 'llm/qwen' }, { operations: ['chat'] })],
    }));
    const laptop = await row('Laptop');
    await user.click(within(laptop).getByRole('button', { name: 'Let Laptop use a model' }));
    const uses = within(laptop).getByLabelText('For');
    expect(uses).toBeDisabled();
    await user.selectOptions(within(laptop).getByLabelText('Model'), 'Qwen');
    // `chat` is a name of its own here: without its box it could not be taken away.
    expect(within(laptop).getByRole('checkbox', { name: 'Chat' })).toBeChecked();
    await user.selectOptions(within(laptop).getByLabelText('Model'), 'Other');
    expect(uses).toHaveValue('all');
    await user.selectOptions(uses, 'Only some uses');
    expect(within(laptop).queryByRole('checkbox', { checked: true })).toBeNull();
  });

  it('tells a grant for nothing from one for everything', async () => {
    open(policy({ grants: [grant('g1', LAPTOP, { kind: 'model', model: 'llm/qwen' }, { operations: [] })] }));
    expect(await row('Laptop')).toHaveTextContent('QwenNo uses');
  });

  it('shows a value at once, and makes no other until it is put away', async () => {
    const { api, user } = open();
    await user.click(await screen.findByRole('button', { name: 'New key' }));
    // The policy does not answer again: the value does not wait for it.
    api.get_access_policy.mockImplementation(() => new Promise(() => undefined));
    await user.keyboard('Laptop{Enter}');
    expect(await screen.findByTestId('access-issued')).toHaveTextContent(VALUE);
    expect(screen.getByRole('button', { name: 'New key' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Replace the key of Laptop' })).toBeDisabled();
  });

  it('makes no key from a form that was open while another was replaced', async () => {
    const { api, user } = open();
    await user.click(await screen.findByRole('button', { name: 'New key' }));
    await user.keyboard('Tablet');
    await user.click(screen.getByRole('button', { name: 'Replace the key of Laptop' }));
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Replace' }));
    await screen.findByTestId('access-issued');
    expect(screen.getByRole('button', { name: 'Make key' })).toBeDisabled();
    await user.type(screen.getByLabelText('Name'), '{Enter}');
    expect(api.create_endpoint_key).not.toHaveBeenCalled();
  });

  it('keeps a value while another change is refused', async () => {
    const { user } = open(policy(), {
      set_access_settings: vi.fn(() => Promise.resolve({ success: false, reason: 'The keychain is locked.' })),
    });
    await user.click(await screen.findByRole('button', { name: 'New key' }));
    await user.keyboard('Laptop{Enter}');
    await screen.findByTestId('access-issued');
    await waitFor(() => expect(screen.queryByRole('form', { name: 'New key' })).toBeNull());
    await user.click(screen.getByRole('switch'));
    expect(await screen.findByRole('alert')).toHaveTextContent('The keychain is locked.');
    expect(screen.getByRole('switch')).toHaveFocus();
    expect(screen.getByTestId('access-issued')).toHaveTextContent(VALUE);
    for (const name of ['New key', 'Replace the key of Laptop']) {
      expect(screen.getByRole('button', { name })).toBeDisabled();
    }
  });

  it('says when a revoked key is still in the keychain', async () => {
    const { user } = open(policy(), {
      revoke_endpoint_key: vi.fn(() => Promise.resolve({ success: true, reason: 'Its value is still in the keychain.' })),
    });
    await user.click(await screen.findByRole('button', { name: 'Revoke Laptop' }));
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Revoke' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Its value is still in the keychain.');
    await waitFor(() => expect(screen.getByRole('heading', { name: 'Endpoint keys' })).toHaveFocus());
  });

  it('shows a new key once, to copy', async () => {
    const { api, onCopy, user } = open();
    await user.click(await screen.findByRole('button', { name: 'New key' }));
    const form = screen.getByRole('form', { name: 'New key' });
    expect(within(form).getByLabelText('Name')).toHaveFocus();
    await user.keyboard('{Tab}{Tab}{Tab}');
    await user.click(within(form).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'New key' })).toHaveFocus());
    await user.keyboard('{Enter}Laptop');
    await user.type(screen.getByLabelText('Who uses it (optional)'), 'Sam{Enter}');
    expect(api.create_endpoint_key).toHaveBeenCalledWith('Laptop', 'Sam');
    const issued = await screen.findByTestId('access-issued');
    expect(issued).toHaveTextContent(VALUE);
    expect(issued).toHaveFocus();
    await user.click(within(issued).getByRole('button', { name: 'Copy the key' }));
    expect(onCopy).toHaveBeenCalledWith(VALUE, 'Key');
    await user.click(within(issued).getByRole('button', { name: 'Done' }));
    expect(document.body).not.toHaveTextContent(VALUE);
    expect(screen.getByRole('heading', { name: 'Endpoint keys' })).toHaveFocus();
  });

  it('asks before a key is replaced or revoked', async () => {
    const { api, user } = open();
    const laptop = await row('Laptop');
    await user.click(within(laptop).getByRole('button', { name: 'Revoke Laptop' }));
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(api.revoke_endpoint_key).not.toHaveBeenCalled();
    await user.click(within(laptop).getByRole('button', { name: 'Revoke Laptop' }));
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Revoke' }));
    expect(api.revoke_endpoint_key).toHaveBeenCalledWith('k1');

    await waitFor(() => expect(within(laptop).getByRole('button', { name: 'Replace the key of Laptop' })).toBeEnabled());
    await user.click(within(laptop).getByRole('button', { name: 'Replace the key of Laptop' }));
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Replace' }));
    expect(api.rotate_endpoint_key).toHaveBeenCalledWith('k1');
    expect(await screen.findByTestId('access-issued')).toHaveTextContent(VALUE);
  });

  it('shows the backend’s reason when a change is refused, and keeps its setting', async () => {
    const { user } = open(policy(), {
      set_access_settings: vi.fn(() => Promise.resolve({ success: false, reason: 'The keychain is locked.' })),
    });
    const toggle = await screen.findByRole('switch', { name: /Refuse apps that send no key/ });
    await user.click(toggle);
    expect(await screen.findByRole('alert')).toHaveTextContent('The keychain is locked.');
    expect(toggle).toHaveAttribute('aria-checked', 'false');
  });

  it('takes no changes while the saved policy cannot be used', async () => {
    open(policy({ unavailable_reason: 'The policy file is from a newer Pumas.' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The policy file is from a newer Pumas.');
    expect(screen.getByRole('button', { name: 'New key' })).toBeDisabled();
    expect(screen.getByRole('switch')).toBeDisabled();
  });

  it('says why when the policy cannot be read', async () => {
    open(policy(), { get_access_policy: vi.fn(() => Promise.reject(new Error('The backend is not running.'))) });
    expect(await screen.findByRole('alert')).toHaveTextContent('The backend is not running.');
    expect(screen.queryByText('Loading…')).toBeNull();
  });
});
