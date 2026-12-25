import type { UsageReportQuery, UsageTotals } from '../../../types/api-usage';
import { codeWords } from '../../../utils/codeWords';

/** Words and periods for the usage report. The backend does the counting. */

export type GroupBy = NonNullable<UsageReportQuery['group_by']>[number];

export const GROUPS: readonly { by: GroupBy; label: string }[] = [
  { by: 'model', label: 'Model' },
  { by: 'principal', label: 'Caller' },
  { by: 'user', label: 'User' },
  { by: 'app', label: 'App' },
  { by: 'group', label: 'Group' },
  { by: 'operation', label: 'Use' },
  { by: 'provider', label: 'Engine' },
  { by: 'day', label: 'Day' },
];

/** `days` back from today, today included; `null` is everything kept. */
export const PERIODS: readonly { label: string; days: number | null }[] = [
  { label: 'Today', days: 1 },
  { label: '7 days', days: 7 },
  { label: '30 days', days: 30 },
  { label: 'All', days: null },
];

/** Midnight here, at the start of the period's first day. */
export function periodStart(days: number | null, now: Date): string | null {
  if (days === null) return null;
  return new Date(now.getFullYear(), now.getMonth(), now.getDate() - (days - 1)).toISOString();
}

/** An amount the responses reported; a dash where none did. */
export function amountText(amount: number | undefined): string {
  return amount === undefined ? '–' : amount.toLocaleString('en-US', { maximumFractionDigits: 0 });
}

export function durationText(seconds: number | undefined): string {
  if (seconds === undefined) return '–';
  const whole = Math.round(seconds);
  return whole < 60 ? `${whole} s` : `${amountText(Math.floor(whole / 60))} min ${whole % 60} s`;
}

/** How the requests that did not complete ended, such as "3 refused, 1 failed". */
export function otherOutcomes(totals: UsageTotals): string {
  return Object.entries(totals.outcomes)
    .filter(([outcome]) => outcome !== 'completed')
    .map(([outcome, count]) => `${amountText(count)} ${outcome === 'unknown' ? 'with an unknown result' : outcome}`)
    .join(', ');
}

/** Why requests were refused, by the backend's codes. */
export function refusalText(totals: UsageTotals): string {
  return Object.entries(totals.refusals)
    .map(([code, count]) => `${codeWords(code).replace(/^Http (?=\d)/, 'HTTP ')}: ${amountText(count)}`)
    .join(', ');
}
