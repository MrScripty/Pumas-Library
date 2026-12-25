import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { BudgetsResponse, BudgetStatus } from '../../../types/api-usage';
import type { Callers } from '../../../hooks/useCallers';
import { Budgets } from './Budgets';

const callers: Callers = {
  names: new Map([['owner', 'Owner'], ['endpoint_key:k1', 'Laptop']]),
  budgeted: [{ principal: 'owner', name: 'Owner' }, { principal: 'endpoint_key:k1', name: 'Laptop' }],
  users: ['Sam'],
};
const providers = new Map([['openai', 'OpenAI'], ['gemini', 'Gemini']]);

function status(budget: Partial<BudgetStatus['budget']>, more: Partial<BudgetStatus> = {}): BudgetStatus {
  return {
    budget: { id: 'b1', period: { kind: 'month' }, limit: { unit: 'usd', amount: '5' }, created_at: '2026-12-01T00:00:00Z', ...budget },
    spent: '1.25',
    reserved: '0.10',
    left: '3.65',
    used_fraction: 0.27,
    period_start: '2026-12-01T00:00:00Z',
    resets_at: '2027-01-01T00:00:00Z',
    unknown_cost: 0,
    ...more,
  };
}

function open(budgets: BudgetStatus[], props: Partial<Parameters<typeof Budgets>[0]> = {}) {
  const answer = (): Promise<BudgetsResponse> => Promise.resolve({ success: true, reason: null, budgets });
  const api = {
    get_budgets: vi.fn(answer),
    set_budget: vi.fn(answer),
    remove_budget: vi.fn((): Promise<BudgetsResponse> => Promise.resolve({ success: true, reason: null, budgets: [] })),
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  render(<Budgets providers={providers} callers={callers} {...props} />);
  return { api, user: userEvent.setup() };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

describe('Budgets', () => {
  it('shows what is left, what is held and whose budget it is', async () => {
    open([
      status({ provider: 'openai', principal: 'endpoint_key:k1' }, { unknown_cost: 2 }),
      status({ id: 'b2', user: 'Sam', period: { kind: 'rolling_days', days: 7 }, limit: { unit: 'tokens', amount: 5000 } },
        { spent: '5200', reserved: '0', left: '0', used_fraction: 1.04 }),
    ]);
    const [money, tokens] = await screen.findAllByTestId('budget');
    expect(money).toHaveTextContent('$5 each month');
    expect(money).toHaveTextContent('OpenAI, Laptop');
    expect(money).toHaveTextContent('$1.25 used · $0.10 held by requests that run now');
    expect(money).toHaveTextContent('$3.65 left');
    expect(money).toHaveTextContent('2 requests have a cost that is not known and not counted here.');
    expect(within(money as HTMLElement).getByRole('meter')).toHaveAttribute('aria-valuetext', '$3.65 left of $5');
    expect(tokens).toHaveTextContent('5,000 tokens in any 7 days');
    expect(tokens).toHaveTextContent('All cloud models, keys of Sam');
    expect(tokens).toHaveTextContent('0 tokens left');
    expect(within(tokens as HTMLElement).getByRole('meter')).toHaveAttribute('aria-valuenow', '100');
  });

  it('makes a budget for a user, and shows why one is refused', async () => {
    const { api, user } = open([]);
    await user.click(await screen.findByRole('button', { name: 'Set a budget' }));
    await user.type(screen.getByLabelText('At most'), '300');
    await user.selectOptions(screen.getByLabelText('Of'), 'Requests');
    await user.selectOptions(screen.getByLabelText('Period'), 'In any number of days');
    await user.selectOptions(screen.getByLabelText('For'), 'Gemini');
    await user.selectOptions(screen.getByLabelText('Used by'), 'All keys of Sam');
    api.set_budget.mockResolvedValueOnce({ success: false, reason: 'The usage ledger is not writable.' });
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The usage ledger is not writable.');
    // What was typed is still there to send again.
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Save' })).toBeNull());
    expect(screen.queryByRole('alert')).toBeNull();
    expect(api.set_budget).toHaveBeenLastCalledWith({
      provider: 'gemini', user: 'Sam', period: { kind: 'rolling_days', days: 30 }, limit: { unit: 'requests', amount: 300 },
    });
  });

  it('changes a budget from what it is, and asks before one is removed', async () => {
    const { api, user } = open([status({ provider: 'openai', principal: 'endpoint_key:gone' })]);
    await user.click(await screen.findByRole('button', { name: 'Change $5 each month' }));
    expect(screen.getByLabelText('Used by')).toHaveValue('endpoint_key:gone');
    await user.clear(screen.getByLabelText('At most'));
    await user.type(screen.getByLabelText('At most'), '7.50');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    expect(api.set_budget).toHaveBeenCalledWith({
      id: 'b1', provider: 'openai', principal: 'endpoint_key:gone', period: { kind: 'month' }, limit: { unit: 'usd', amount: '7.50' },
    });
    await user.click(await screen.findByRole('button', { name: 'Remove $5 each month' }));
    expect(api.remove_budget).not.toHaveBeenCalled();
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Remove' }));
    expect(api.remove_budget).toHaveBeenCalledWith('b1');
    expect(await screen.findByText('No limit set.')).toBeInTheDocument();
  });

  it('on a provider’s page holds that provider’s budgets and those of all', async () => {
    open([status({ provider: 'openai' }), status({ id: 'b2', provider: 'gemini' }), status({ id: 'b3' })], { provider: 'openai' });
    const shown = await screen.findAllByTestId('budget');
    expect(shown.map((row) => row.textContent)).toEqual([
      expect.stringContaining('OpenAI, everyone'), expect.stringContaining('All cloud models, everyone'),
    ]);
  });

  it('says why budgets cannot be read', async () => {
    const { api } = open([]);
    api.get_budgets.mockRejectedValue(new Error('The backend is not running.'));
    render(<Budgets providers={providers} callers={callers} version={1} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('The backend is not running.');
  });
});
