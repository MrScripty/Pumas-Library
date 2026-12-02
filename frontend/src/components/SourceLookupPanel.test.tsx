import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { decodeReidentifyReport, decodeSourceLookupStatus } from './sourceLookup';

const { getStatus, reidentify } = vi.hoisted(() => ({ getStatus: vi.fn(), reidentify: vi.fn() }));

vi.mock('../api/adapter', () => ({
  api: { get_source_lookup_status: getStatus, reidentify_imported_models: reidentify },
  isAPIAvailable: () => true,
}));

import { SourceLookupPanel } from './SourceLookupPanel';

const counts = { queued: 0, running: 0, applied: 1, lookup_not_found: 1, needs_confirmation: 1, deferred: 1, failed: 0 };
const STATUS = {
  success: true,
  status: {
    enabled: true,
    concurrency: 1,
    counts,
    models: [
      { model_id: 'llm/acme/offline', state: 'deferred', reason: 'the Hub could not be reached', retry_at: 'not a time', updated_at: '2026-12-01T00:00:00Z' },
    ],
    last_pass_at: '2026-12-01T00:00:00Z',
  },
  records: [
    { model_id: 'llm/acme/ambiguous', lookup: { state: 'needs_confirmation', at: '2026-12-01T00:00:00Z',
      reason: 'two repositories publish these bytes', candidates: ['acme/a', 'acme/b'], automatic: true } },
    { model_id: 'llm/acme/missing', lookup: { state: 'lookup_not_found', at: '2026-12-01T00:00:00Z',
      reason: 'no repository publishes these bytes', automatic: true } },
    { model_id: 'llm/acme/known', lookup: { state: 'applied', at: '2026-12-01T00:00:00Z', reason: 'bytes match', automatic: true } },
  ],
};

function report(modelId: string, lookup: object | null, reasons: string[] = []) {
  return { success: true, report: { dry_run: false, items: [
    { model_id: modelId, identification: {}, ...(lookup ? { lookup } : {}), changes: {}, applied: false, reasons },
  ] } };
}

async function openPanel() {
  render(<SourceLookupPanel onChanged={onChanged} />);
  fireEvent.click(screen.getByRole('button', { name: /Source lookup/ }));
  await screen.findByText('llm/acme/ambiguous');
}

const onChanged = vi.fn();

describe('source lookup decoders', () => {
  it('accept the documented replies, tolerate additive fields and refuse wrong types', () => {
    const decoded = decodeSourceLookupStatus({ ...STATUS, future: 1 });
    expect(decoded.ok && decoded.value.records.map((record) => record.lookup.state))
      .toEqual(['needs_confirmation', 'lookup_not_found', 'applied']);
    // An older backend without `records` lists no recorded answers.
    const older = decodeSourceLookupStatus({ success: true, status: STATUS.status });
    expect(older.ok && older.value.records).toEqual([]);
    expect(decodeSourceLookupStatus({ ...STATUS, records: [{ model_id: 'x', lookup: { state: 'maybe' } }] }))
      .toEqual({ ok: false, message: 'records[0].lookup.state is not a known state' });
    expect(decodeSourceLookupStatus({ success: true, status: { ...STATUS.status, counts: { ...counts, queued: -1 } } }).ok).toBe(false);
    expect(decodeReidentifyReport(report('m', null, ['offline'])))
      .toEqual({ ok: true, value: [{ model_id: 'm', lookup: null, applied: false, reasons: ['offline'] }] });
    expect(decodeReidentifyReport({ success: true, report: { items: [{ model_id: 'm', applied: 'yes' }] } }).ok).toBe(false);
  });
});

describe('SourceLookupPanel', () => {
  beforeEach(() => {
    getStatus.mockReset().mockResolvedValue(STATUS);
    reidentify.mockReset();
    onChanged.mockReset();
  });

  it('shows each record that needs attention with its reason verbatim', async () => {
    await openPanel();
    expect(screen.getByText('two repositories publish these bytes')).toBeInTheDocument();
    expect(screen.getByText(/no repository publishes these bytes/)).toBeInTheDocument();
    expect(screen.getByText(/the Hub could not be reached\. Next try not a time\./)).toBeInTheDocument();
    expect(screen.getByText('1 sources were confirmed by their bytes.')).toBeInTheDocument();
    expect(screen.getByText(/Background lookup is on/)).toHaveTextContent('1 lookup not found');
    expect(screen.getByRole('button', { name: /Source lookup/ })).toHaveAttribute('aria-expanded', 'true');
  });

  it('confirms the chosen candidate as a claim, reports the answer and refreshes', async () => {
    reidentify.mockResolvedValue(report('llm/acme/ambiguous',
      { state: 'applied', at: '2026-12-02T00:00:00Z', reason: 'acme/b publishes these bytes', automatic: false },
      ['config.json fetched']));
    await openPanel();
    const confirm = screen.getByRole('button', { name: 'Confirm' });
    expect(confirm).toBeDisabled();
    fireEvent.click(screen.getByRole('radio', { name: 'acme/b' }));
    fireEvent.click(confirm);
    await waitFor(() => expect(reidentify).toHaveBeenCalledWith(['llm/acme/ambiguous'], false, { 'llm/acme/ambiguous': 'acme/b' }));
    expect(await screen.findByText(/applied\. acme\/b publishes these bytes/)).toBeInTheDocument();
    expect(screen.getByText('config.json fetched')).toBeInTheDocument();
    expect(onChanged).toHaveBeenCalled();
    await waitFor(() => expect(getStatus).toHaveBeenCalledTimes(2));
  });

  it('retries a lookup without a claim', async () => {
    reidentify.mockResolvedValue(report('llm/acme/missing',
      { state: 'lookup_not_found', at: '2026-12-02T00:00:00Z', reason: 'still no repository publishes these bytes', automatic: false }));
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Retry the source lookup for llm/acme/missing' }));
    await waitFor(() => expect(reidentify).toHaveBeenCalledWith(['llm/acme/missing'], false, undefined));
    expect(await screen.findByText(/still no repository publishes these bytes/)).toBeInTheDocument();
  });

  it('shows a refused action and an unreadable status with their reasons', async () => {
    reidentify.mockRejectedValue(new Error('Hugging Face is rate limiting this host'));
    await openPanel();
    fireEvent.click(screen.getByRole('button', { name: 'Retry the source lookup for llm/acme/missing' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Hugging Face is rate limiting this host');

    getStatus.mockResolvedValue({ success: true, status: { enabled: 'yes' } });
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(screen.getAllByRole('alert').map((alert) => alert.textContent)).toEqual([
      'The source lookup status could not be read: status.enabled is not true or false.',
      'Hugging Face is rate limiting this host',
    ]));
  });
});
