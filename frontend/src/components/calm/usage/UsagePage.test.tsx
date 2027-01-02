import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { UsageReport, UsageReportQuery, UsageReportResponse, UsageTotals } from '../../../types/api-usage';
import type { ModelInfo } from '../../../types/apps';
import { UsagePage } from './UsagePage';
import { durationText, periodStart } from './usageText';

function totals(overrides: Partial<UsageTotals> = {}): UsageTotals {
  return { requests: 1, outcomes: { completed: 1 }, refusals: {}, usage: {}, without_usage: 0, ...overrides };
}

const FULL: UsageReport = {
  totals: totals({
    requests: 1204,
    outcomes: { completed: 1200, refused: 3, unknown: 1 },
    refusals: { access_denied: 3 },
    usage: { input_tokens: 52000, output_tokens: 8100 },
    without_usage: 2,
  }),
  rows: [
    {
      key: { model: 'llm/qwen' },
      totals: totals({
        requests: 1203,
        outcomes: { completed: 1200, refused: 3 },
        refusals: { access_denied: 3 },
        usage: { input_tokens: 52000, output_tokens: 8100 },
      }),
    },
    { key: { model: null }, totals: totals({ outcomes: { unknown: 1 } }) },
  ],
  oldest: '2026-12-01T12:00:00Z',
};

const REPORT: UsageReportResponse = {
  success: true,
  report: FULL,
  settings: { retention_days: null },
  reason: null,
};

const models = [{ id: 'llm/qwen', name: 'Qwen', category: 'llm' }] as ModelInfo[];

function open(overrides: Record<string, unknown> = {}) {
  const api = {
    get_usage_report: vi.fn((_query: UsageReportQuery) => Promise.resolve(REPORT)),
    get_access_policy: vi.fn(() =>
      Promise.resolve({
        principals: [{ principal: 'owner', name: 'Owner', shares_by_name: false }],
        keys: [{ id: 'k0', label: 'Old phone', created_at: '2026-12-01T10:00:00Z', revoked_at: '2026-12-20T10:00:00Z' }],
      })),
    set_usage_settings: vi.fn(() => Promise.resolve({ success: true })),
    clear_usage_records: vi.fn(() => Promise.resolve({ success: true, cleared: 1204 })),
    get_remote_providers: vi.fn(() => Promise.resolve({ success: true, providers: [{ id: 'openai', display_name: 'OpenAI', enabled: true }] })),
    onRemoteProviderUpdate: vi.fn(() => () => undefined),
    get_budgets: vi.fn(() => Promise.resolve({ success: true, budgets: [] })),
    ...overrides,
  };
  (window as unknown as { electronAPI: unknown }).electronAPI = api;
  render(<UsagePage libraryModels={models} engineNames={new Map([['llama_cpp', 'llama.cpp']])} />);
  return { api, user: userEvent.setup() };
}

afterEach(() => {
  delete (window as unknown as { electronAPI?: unknown }).electronAPI;
});

describe('UsagePage', () => {
  it('says when requests are missing from the report', async () => {
    const incomplete = 'Not recorded since Pumas started: 2 requests (disk full)';
    open({ get_usage_report: vi.fn(() => Promise.resolve({ ...REPORT, incomplete })) });
    expect(await screen.findByTestId('usage-incomplete')).toHaveTextContent(incomplete);
    expect(screen.getByTestId('usage-totals')).toBeVisible();
  });

  it('shows the totals and one row per model, without guessing what was not reported', async () => {
    open();
    const facts = await screen.findByTestId('usage-totals');
    expect(facts).toHaveTextContent('Requests1,204');
    expect(facts).toHaveTextContent('Tokens in52,000');
    expect(facts).toHaveTextContent('Not completed3 refused, 1 with an unknown result');
    const table = screen.getByRole('table', { name: 'Usage by model' });
    expect(within(table).getByRole('row', { name: /^Qwen/ })).toHaveTextContent('Qwen1,20352,0008,1003 refusedAccess denied: 3');
    expect(within(table).getByRole('row', { name: /^Not known/ })).toHaveTextContent('Not known1––1 with an unknown result');
    expect(screen.getByTestId('usage-without')).toHaveTextContent('2 of these requests reported no usage');
  });

  it('says what refused callers of a shared cloud model asked for', async () => {
    const refused = totals({
      requests: 9,
      outcomes: { refused: 9 },
      refusals: { field_not_allowed: 9 },
      asked_for: { image: 1, more_thinking: 6, unknown_field: 2 },
    });
    const report = { ...FULL, totals: refused, rows: [{ key: { model: 'llm/qwen' }, totals: refused }] };
    open({ get_usage_report: vi.fn(() => Promise.resolve({ ...REPORT, report })) });
    expect(await screen.findByRole('row', { name: /^Qwen/ })).toHaveTextContent(
      'Field not allowed: 9Asked for an image: 1, more thinking: 6, a field Pumas does not know: 2',
    );
  });

  it('shows what cloud requests cost, where it comes from and what is not in it', async () => {
    const cost = totals({
      requests: 9,
      cost: [
        { unit: 'USD', source: 'provider_reported', amount: '1.25', requests: 3 },
        { unit: 'USD', source: 'computed', prices: 'price_list', amount: '0.0125', requests: 1 },
        { unit: 'USD', source: 'free', prices: 'free', amount: '0.00', requests: 2 },
      ],
      known_cost: { USD: '1.2625' },
      unknown_cost: 1,
      unsettled: { requests: 2, amounts: { USD: '0.40' } },
      held: { requests: 1, amounts: { USD: '0.10' } },
      overruns: { requests: 1, reserved: { USD: '0.10' }, charged: { USD: '0.20' } },
    });
    open({ get_usage_report: vi.fn(() => Promise.resolve({ ...REPORT, report: { ...FULL, totals: cost, rows: [
      { key: { model: 'openai:small' }, totals: cost },
      { key: { model: 'openai:odd' }, totals: totals({ unknown_cost: 1 }) },
      { key: { model: 'llm/qwen' }, totals: totals() },
    ] } })) });
    expect(await screen.findByTestId('usage-totals')).toHaveTextContent('Cost$1.26252 unsettled, 1 not known');
    const lines = within(screen.getByTestId('usage-cost')).getAllByRole('listitem').map((line) => line.textContent);
    expect(lines).toEqual([
      '$1.25 stated by the provider, 3 requests',
      '$0.0125 computed with prices from its price page, 1 request',
      '2 requests to a provider that charges nothing',
      '1 request at a cost that is not known.',
      '2 requests ended without saying what they used. The provider may bill for them. Budgets count $0.40, the most that those with a known price can cost.',
      '1 request cost $0.20, more than the $0.10 Pumas had reserved.',
      '1 request running now. $0.10 is held for those with a known price.',
    ]);
    // What is not known is never a zero, and a local model has no cost.
    expect(screen.getByRole('row', { name: /^openai:odd/ })).toHaveTextContent('Not known');
    expect(screen.getByRole('row', { name: /^Qwen/ })).not.toHaveTextContent('$');
    expect(await screen.findByRole('heading', { name: 'Budgets' })).toBeInTheDocument();
  });

  it('has no budgets while no provider is on and none is set', async () => {
    const { api } = open({
      get_remote_providers: vi.fn(() => Promise.resolve({ success: true, providers: [{ id: 'openai', display_name: 'OpenAI', enabled: false }] })),
    });
    await screen.findByTestId('usage-totals');
    await waitFor(() => expect(api.get_budgets).toHaveBeenCalled());
    expect(screen.queryByRole('heading', { name: 'Budgets' })).toBeNull();
  });

  it('asks the backend for each period and grouping', async () => {
    const { api, user } = open();
    await screen.findByTestId('usage-totals');
    expect(api.get_usage_report).toHaveBeenLastCalledWith(expect.objectContaining({ group_by: ['model'] }));
    await user.click(screen.getByRole('button', { name: 'All' }));
    expect(api.get_usage_report).toHaveBeenLastCalledWith(expect.objectContaining({ from: null }));
    api.get_usage_report.mockResolvedValue({
      ...REPORT,
      report: { ...FULL, rows: [{ key: { principal: 'endpoint_key:k0' }, totals: totals() }] },
    });
    await user.selectOptions(screen.getByLabelText('By'), 'Caller');
    expect(api.get_usage_report).toHaveBeenLastCalledWith(expect.objectContaining({ from: null, group_by: ['principal'] }));
    // A revoked key keeps its name.
    expect(await screen.findByRole('row', { name: /^Old phone/ })).toBeInTheDocument();
  });

  it('names the rows by the grouping they were asked with while the next loads', async () => {
    let answerNext: (answer: UsageReportResponse) => void = () => undefined;
    const { api, user } = open();
    await screen.findByTestId('usage-totals');
    api.get_usage_report.mockImplementationOnce(() => new Promise((resolve) => { answerNext = resolve; }));
    await user.selectOptions(screen.getByLabelText('By'), 'Caller');
    const names = () => screen.getAllByRole('rowheader').map((row) => row.textContent);
    expect(names()).toEqual(['Qwen', 'Not known']);
    expect(screen.getByRole('table', { name: 'Usage by model' })).toBeInTheDocument();
    answerNext({ ...REPORT, report: { ...FULL, rows: [{ key: { principal: 'owner' }, totals: totals() }] } });
    expect(await screen.findByRole('table', { name: 'Usage by caller' })).toBeInTheDocument();
    expect(names()).toEqual(['Owner']);
  });

  it('reads again with the period on the page after a change that took its time', async () => {
    let cleared: (answer: { success: boolean; cleared: number }) => void = () => undefined;
    const { api, user } = open({ clear_usage_records: vi.fn(() => new Promise((resolve) => { cleared = resolve; })) });
    await screen.findByTestId('usage-totals');
    await user.click(screen.getByRole('button', { name: 'Clear' }));
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Clear' }));
    await user.click(screen.getByRole('button', { name: 'All' }));
    const reads = api.get_usage_report.mock.calls.length;
    cleared({ success: true, cleared: 1 });
    await waitFor(() => expect(api.get_usage_report).toHaveBeenCalledTimes(reads + 1));
    expect(api.get_usage_report).toHaveBeenLastCalledWith(expect.objectContaining({ from: null }));
  });

  it('starts today anew at each read, also after midnight', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    const { api, user } = open();
    await user.click(await screen.findByRole('button', { name: 'Today' }));
    const first = api.get_usage_report.mock.lastCall?.[0].from;
    vi.setSystemTime(new Date(Date.now() + 24 * 60 * 60 * 1000));
    await user.click(screen.getByRole('button', { name: 'Refresh' }));
    const second = api.get_usage_report.mock.lastCall?.[0].from;
    vi.useRealTimers();
    expect(Date.parse(second ?? '')).toBeGreaterThan(Date.parse(first ?? ''));
  });

  it('shows no figures of another period when a read fails', async () => {
    const { api, user } = open();
    await screen.findByTestId('usage-totals');
    api.get_usage_report.mockRejectedValue(new Error('The backend is not running.'));
    await user.click(screen.getByRole('button', { name: 'All' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('The backend is not running.');
    expect(screen.queryByTestId('usage-totals')).toBeNull();
  });

  it('drops an answer that a newer question overtook', async () => {
    let answerFirst: (answer: UsageReportResponse) => void = () => undefined;
    const get = vi.fn()
      .mockImplementationOnce(() => new Promise<UsageReportResponse>((resolve) => { answerFirst = resolve; }))
      .mockResolvedValue(REPORT);
    const { user } = open({ get_usage_report: get });
    await user.click(screen.getByRole('button', { name: 'Today' }));
    await screen.findByTestId('usage-totals');
    answerFirst({ ...REPORT, report: { ...FULL, totals: totals({ requests: 7 }) } });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Refresh' })).toHaveAttribute('aria-busy', 'false'));
    expect(screen.getByTestId('usage-totals')).toHaveTextContent('Requests1,204');
  });

  it('asks before a retention deletes records, and before clearing them', async () => {
    const { api, user } = open();
    const days = await screen.findByLabelText(/Keep for this many days/);
    await user.type(days, '30{Enter}');
    expect(api.set_usage_settings).not.toHaveBeenCalled();
    const dialog = screen.getByRole('alertdialog');
    expect(dialog).toHaveTextContent('Records older than 30 days are deleted now');
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(days).toHaveValue(null);
    await user.type(days, '30{Enter}');
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Delete' }));
    expect(api.set_usage_settings).toHaveBeenCalledTimes(1);
    expect(api.set_usage_settings).toHaveBeenCalledWith({ retention_days: 30 });

    await user.click(screen.getByRole('button', { name: 'Clear' }));
    await user.click(within(screen.getByRole('alertdialog')).getByRole('button', { name: 'Clear' }));
    expect(api.clear_usage_records).toHaveBeenCalled();
  });

  it('shows why there is no report', async () => {
    open({
      get_usage_report: vi.fn(() =>
        Promise.resolve({ success: false, report: null, settings: null, reason: 'The usage ledger is from a newer Pumas.' })),
    });
    expect(await screen.findByRole('alert')).toHaveTextContent('The usage ledger is from a newer Pumas.');
    expect(screen.queryByText('Loading…')).toBeNull();
  });
});

describe('usageText', () => {
  it('starts a period at midnight, today included', () => {
    const now = new Date(2026, 11, 25, 15, 30);
    expect(periodStart(1, now)).toBe(new Date(2026, 11, 25).toISOString());
    expect(periodStart(7, now)).toBe(new Date(2026, 11, 19).toISOString());
    expect(periodStart(null, now)).toBeNull();
  });

  it('writes audio in minutes and seconds', () => {
    expect(durationText(undefined)).toBe('–');
    expect(durationText(59.7)).toBe('1 min 0 s');
    expect(durationText(12)).toBe('12 s');
  });
});
