import { useCallback, useEffect, useMemo, useState } from 'react';
import { ArrowDownToLine, ArrowUpFromLine, AudioWaveform, CircleOff, Image, RefreshCw, Sigma } from 'lucide-react';
import type { ModelInfo } from '../../../types/apps';
import type { AccessPolicyResponse } from '../../../types/api-access';
import type { UsageReportQuery, UsageReportRow, UsageSettings, UsageTotals } from '../../../types/api-usage';
import { getElectronAPI } from '../../../api/adapter';
import { useUsageReport } from '../../../hooks/useUsageReport';
import { codeWords } from '../../../utils/codeWords';
import { ConfirmationDialog } from '../../ConfirmationDialog';
import { Tooltip } from '../../ui';
import { Fact } from '../Fact';
import { formatDay } from '../access/accessText';
import { amountText, durationText, GROUPS, otherOutcomes, PERIODS, periodStart, refusalText, type GroupBy } from './usageText';

/**
 * What the served models were used for (ADR 0018 section 7): requests and the
 * usage their answers reported, by period and by one grouping. The backend
 * counts; this page asks and shows.
 */
export function UsagePage({ libraryModels, engineNames }: {
  libraryModels: readonly ModelInfo[];
  engineNames: ReadonlyMap<string, string>;
}) {
  const [days, setDays] = useState<number | null>(7);
  const [by, setBy] = useState<GroupBy>('model');
  const ask = useCallback(
    (): UsageReportQuery => ({ from: periodStart(days, new Date()), group_by: [by] }),
    [days, by],
  );
  const { answer, answered, error, loading, refresh, change } = useUsageReport(ask);
  const callers = useCallerNames();
  const models = useMemo(() => new Map(libraryModels.map((model) => [model.id, model.name])), [libraryModels]);
  const report = answer?.report ?? null;
  // The rows on the page may still be those of the last grouping.
  const shownBy = answered?.group_by?.[0] ?? by;

  const name = (value: string | null | undefined): string => {
    if (value === null || value === undefined) return 'Not known';
    switch (shownBy) {
      case 'model': return models.get(value) ?? value;
      case 'principal': return callers.get(value) ?? value;
      case 'operation': return codeWords(value);
      case 'provider': return engineNames.get(value) ?? value;
      case 'day': return formatDay(`${value}T00:00:00`);
      default: return value;
    }
  };

  return (
    <div className="view" data-testid="usage-view">
      <div className="view-head">
        <div>
          <h1>Usage</h1>
          <p className="sub note">Requests to the models that Pumas serves. Prompts and answers are not kept.</p>
        </div>
        <div className="end">
          <Tooltip content="Refresh">
            <button type="button" className="btn icon" aria-label="Refresh" aria-busy={loading} onClick={() => void refresh()}>
              <RefreshCw className="i sm" aria-hidden="true" />
            </button>
          </Tooltip>
        </div>
      </div>
      <div className="page-notes">
        {error && <p className="message error" role="alert" data-testid="usage-error">{error}</p>}
        {answer?.incomplete && <p className="message warn" role="status" data-testid="usage-incomplete">{answer.incomplete}</p>}
      </div>
      <div className="usage-choices">
        <div className="filters" role="group" aria-label="Period">
          {PERIODS.map((period) => (
            <button key={period.label} type="button" className="chip" aria-pressed={days === period.days} onClick={() => setDays(period.days)}>
              {period.label}
            </button>
          ))}
        </div>
        <label className="usage-by">
          <span className="lbl">By</span>
          <select className="input" value={by} onChange={(event) => setBy(event.target.value as GroupBy)}>
            {GROUPS.map((group) => <option key={group.by} value={group.by}>{group.label}</option>)}
          </select>
        </label>
      </div>
      {!report ? (
        !error && <p className="note" role="status">Loading…</p>
      ) : report.totals.requests === 0 ? (
        <p className="note" role="status">No requests in this period.</p>
      ) : (
        <>
          <Totals totals={report.totals} />
          <Rows heading={GROUPS.find((group) => group.by === shownBy)?.label ?? codeWords(shownBy)} by={shownBy} rows={report.rows} name={name} />
          {report.totals.without_usage > 0 && (
            <p className="note" data-testid="usage-without">
              {amountText(report.totals.without_usage)} of these requests reported no usage, so the amounts leave them out.
            </p>
          )}
        </>
      )}
      {answer?.settings && (
        <Records settings={answer.settings} oldest={report?.oldest ?? null} change={change} />
      )}
    </div>
  );
}

/** Names for callers, from the access policy; a caller it does not know shows by its id. */
function useCallerNames(): ReadonlyMap<string, string> {
  const [policy, setPolicy] = useState<AccessPolicyResponse | null>(null);
  useEffect(() => {
    let current = true;
    void getElectronAPI()
      ?.get_access_policy()
      .then((answer) => {
        if (current) setPolicy(answer);
      })
      .catch(() => undefined);
    return () => {
      current = false;
    };
  }, []);
  return useMemo(
    () => new Map([
      ...(policy?.keys ?? []).map((key) => [`endpoint_key:${key.id}`, key.label] as const),
      ...(policy?.principals ?? []).map(({ principal, name }) => [principal, name] as const),
    ]),
    [policy],
  );
}

function Totals({ totals }: { totals: UsageTotals }) {
  const { usage } = totals;
  const others = otherOutcomes(totals);
  return (
    <dl className="facts" data-testid="usage-totals">
      <Fact icon={<Sigma className="i xs" aria-hidden="true" />} label="Requests">{amountText(totals.requests)}</Fact>
      <Fact icon={<ArrowDownToLine className="i xs" aria-hidden="true" />} label="Tokens in">{amountText(usage['input_tokens'])}</Fact>
      <Fact icon={<ArrowUpFromLine className="i xs" aria-hidden="true" />} label="Tokens out">{amountText(usage['output_tokens'])}</Fact>
      {usage['images'] !== undefined && (
        <Fact icon={<Image className="i xs" aria-hidden="true" />} label="Images">{amountText(usage['images'])}</Fact>
      )}
      {usage['audio_seconds'] !== undefined && (
        <Fact icon={<AudioWaveform className="i xs" aria-hidden="true" />} label="Audio">{durationText(usage['audio_seconds'])}</Fact>
      )}
      {others && <Fact icon={<CircleOff className="i xs" aria-hidden="true" />} label="Not completed">{others}</Fact>}
    </dl>
  );
}

function Rows({ heading, by, rows, name }: {
  heading: string;
  by: GroupBy;
  rows: readonly UsageReportRow[];
  name: (value: string | null | undefined) => string;
}) {
  const images = rows.some((row) => row.totals.usage['images'] !== undefined);
  const audio = rows.some((row) => row.totals.usage['audio_seconds'] !== undefined);
  return (
    <div className="usage-scroll">
      <table className="usage-table" aria-label={`Usage by ${heading.toLowerCase()}`}>
        <thead>
          <tr>
            <th scope="col">{heading}</th>
            <th scope="col">Requests</th>
            <th scope="col">Tokens in</th>
            <th scope="col">Tokens out</th>
            {images && <th scope="col">Images</th>}
            {audio && <th scope="col">Audio</th>}
            <th scope="col">Not completed</th>
          </tr>
        </thead>
        <tbody>
          {rows.map(({ key, totals }) => {
            const refusals = refusalText(totals);
            return (
              <tr key={key[by] ?? ''}>
                <th scope="row">{name(key[by])}</th>
                <td>{amountText(totals.requests)}</td>
                <td>{amountText(totals.usage['input_tokens'])}</td>
                <td>{amountText(totals.usage['output_tokens'])}</td>
                {images && <td>{amountText(totals.usage['images'])}</td>}
                {audio && <td>{durationText(totals.usage['audio_seconds'])}</td>}
                <td className="outcomes">
                  {otherOutcomes(totals)}
                  {refusals && <small>{refusals}</small>}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** How long records are kept, and clearing them. */
function Records({ settings, oldest, change }: {
  settings: UsageSettings;
  oldest: string | null;
  change: ReturnType<typeof useUsageReport>['change'];
}) {
  const [asking, setAsking] = useState<{ days: number | null } | 'clear' | null>(null);
  const saved = settings.retention_days ?? null;
  const [draft, setDraft] = useState<string | null>(null);
  const shown = draft ?? (saved === null ? '' : String(saved));

  const save = () => {
    if (draft === null) return;
    const days = draft.trim() === '' ? null : Number(draft);
    if (days === saved) setDraft(null);
    // Keeping records for longer deletes nothing, so it needs no question.
    else if (days === null || (saved !== null && days > saved)) void set(days);
    else setAsking({ days });
  };
  const set = async (days: number | null) => {
    setDraft(null);
    await change((api) => api.set_usage_settings({ retention_days: days }));
  };
  const clearing = asking === 'clear';

  return (
    <section className="section usage-records" aria-labelledby="usage-records-h">
      <div className="sec-h">
        <h2 id="usage-records-h">Records</h2>
        {oldest && <p>Since {formatDay(oldest)}</p>}
      </div>
      <form
        className="field"
        onSubmit={(event) => {
          event.preventDefault();
          save();
        }}
      >
        <label htmlFor="usage-retention">
          Keep for this many days
          <small>Empty keeps them until you clear them</small>
        </label>
        <input
          id="usage-retention"
          className="input"
          type="number"
          min={1}
          step={1}
          value={shown}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={(event) => {
            if (event.target.validity.valid) save();
          }}
        />
      </form>
      <div className="field">
        <span>
          All records
          <small>Also sets the call counts in Sharing back to zero</small>
        </span>
        <button type="button" className="btn" disabled={!oldest} onClick={() => setAsking('clear')}>Clear</button>
      </div>
      <ConfirmationDialog
        isOpen={asking !== null}
        title={clearing ? 'Clear all usage records?' : 'Delete older usage records?'}
        message={
          clearing || asking === null
            ? 'They cannot be brought back. The call counts in Sharing start again from zero.'
            : `Records older than ${asking.days} days are deleted now and cannot be brought back. The call counts in Sharing go down with them.`
        }
        confirmLabel={clearing ? 'Clear' : 'Delete'}
        onCancel={() => {
          setAsking(null);
          setDraft(null);
        }}
        onConfirm={() => {
          setAsking(null);
          if (clearing) void change((api) => api.clear_usage_records());
          else if (asking) void set(asking.days);
        }}
      />
    </section>
  );
}
