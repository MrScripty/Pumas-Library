import type { CostTotal, UsageReportQuery, UsageTotals } from '../../../types/api-usage';
import { codeWords } from '../../../utils/codeWords';
import { money, sourceText } from '../cloud/cloudText';

/** Words and periods for the usage report. The backend does the counting. */

export type GroupBy = NonNullable<UsageReportQuery['group_by']>[number];

export const GROUPS: readonly { by: GroupBy; label: string }[] = [
  { by: 'model', label: 'Model' },
  { by: 'principal', label: 'Caller' },
  { by: 'user', label: 'User' },
  { by: 'app', label: 'App' },
  { by: 'group', label: 'Group' },
  { by: 'operation', label: 'Use' },
  { by: 'provider', label: 'Engine or provider' },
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

const ASKED_FOR: Readonly<Record<string, string>> = {
  image: 'an image',
  more_thinking: 'more thinking',
  tools: 'tools',
  known_field: 'another setting',
  unknown_field: 'a field Pumas does not know',
};

/** What refused callers of a shared cloud model had asked for, such as "Asked for more thinking: 6, an image: 3". */
export function askedForText(totals: UsageTotals): string {
  const asked = Object.entries(totals.asked_for ?? {})
    .map(([kind, count]) => `${ASKED_FOR[kind] ?? codeWords(kind).toLowerCase()}: ${amountText(count)}`)
    .join(', ');
  return asked && `Asked for ${asked}`;
}

function moneyList(amounts: Readonly<Record<string, string | undefined>>): string {
  return Object.entries(amounts)
    .flatMap(([currency, amount]) => (amount === undefined ? [] : [money(amount, currency)]))
    .join(' + ');
}

/** Whether anything of `totals` went to a cloud model that can cost money. */
export function hasCost(totals: UsageTotals): boolean {
  return Boolean(totals.cost?.length || totals.unknown_cost || totals.unsettled || totals.held);
}

/** What the requests cost, as far as it is known; never a zero for what is not. */
export function costText(totals: UsageTotals): string {
  if (!hasCost(totals)) return '–';
  if (!totals.cost?.length) return 'Not known';
  return totals.cost.every((cost) => cost.source === 'free') ? 'Free' : moneyList(totals.known_cost ?? {});
}

/** What `costText` leaves out, in a few words. */
export function costNotes(totals: UsageTotals): string {
  const { unsettled, unknown_cost: unknown } = totals;
  return [
    unsettled && `${amountText(unsettled.requests)} unsettled`,
    unknown && totals.cost?.length && `${amountText(unknown)} not known`,
  ].filter(Boolean).join(', ');
}

function requestsText(count: number): string {
  return count === 1 ? '1 request' : `${amountText(count)} requests`;
}

/** Where one amount comes from, such as "$0.12 computed with prices from its price page, 3 requests". */
export function costSourceText({ unit, source, prices, amount, requests }: CostTotal): string {
  if (source === 'free') return `${requestsText(requests)} to a provider that charges nothing`;
  const from = source === 'provider_reported'
    ? 'stated by the provider'
    : prices === 'owner'
      ? 'computed with prices entered by you'
      : `computed with prices ${prices ? sourceText(prices) : 'of the provider'}`;
  return `${money(amount, unit)} ${from}, ${requestsText(requests)}`;
}

/** What the amounts do not hold, one sentence each. */
export function costGaps(totals: UsageTotals): string[] {
  const { unknown_cost: unknown, unsettled, held, overruns } = totals;
  const gaps: string[] = [];
  if (unknown) gaps.push(`${requestsText(unknown)} at a cost that is not known.`);
  if (unsettled) {
    const most = moneyList(unsettled.amounts);
    gaps.push(`${requestsText(unsettled.requests)} ended without saying what they used. The provider may bill for them.${most
      ? ` Budgets count ${most}, the most that those with a known price can cost.`
      : ''}`);
  }
  if (overruns) {
    gaps.push(`${requestsText(overruns.requests)} cost ${moneyList(overruns.charged)}, more than the ${moneyList(overruns.reserved)} Pumas had reserved.`);
  }
  if (held) {
    const most = moneyList(held.amounts);
    gaps.push(`${requestsText(held.requests)} running now.${most ? ` ${most} is held for those with a known price.` : ''}`);
  }
  return gaps;
}
