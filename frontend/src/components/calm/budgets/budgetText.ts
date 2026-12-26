import type { Budget } from '../../../types/api-usage';
import { money } from '../cloud/cloudText';

/** Words for the backend's budgets. Pure presentation. */

export type Limit = Budget['limit'];
export type Period = Budget['period'];

export const UNITS: readonly { unit: Limit['unit']; label: string }[] = [
  { unit: 'usd', label: 'US dollars' },
  { unit: 'tokens', label: 'Tokens' },
  { unit: 'images', label: 'Images' },
  { unit: 'requests', label: 'Requests' },
];

export const PERIOD_KINDS: readonly { kind: Period['kind']; label: string }[] = [
  { kind: 'day', label: 'Each day' },
  { kind: 'week', label: 'Each week' },
  { kind: 'month', label: 'Each month' },
  { kind: 'rolling_days', label: 'In any number of days' },
  { kind: 'none', label: 'In total' },
];

/** An amount of the limit's own unit. The backend's digits are never rounded. */
export function amountOf(unit: Limit['unit'], amount: string | number): string {
  if (unit === 'usd') return money(String(amount), 'USD');
  const count = Number(amount);
  const word = count === 1 ? unit.slice(0, -1) : unit;
  return `${count.toLocaleString('en-US')} ${word}`;
}

export function periodText(period: Period): string {
  switch (period.kind) {
    case 'day': return 'each day';
    case 'week': return 'each week';
    case 'month': return 'each month';
    case 'rolling_days': return period.days === 1 ? 'each day' : `in any ${period.days} days`;
    case 'none': return 'in total';
  }
}

/** The limit in one line, such as "$5.00 each month". */
export function budgetText({ limit, period }: Budget): string {
  return `${amountOf(limit.unit, limit.amount)} ${periodText(period)}`;
}

/** Whom and what a budget covers; nothing named is everything. */
export function scopeText(
  budget: Budget,
  providers: ReadonlyMap<string, string>,
  callers: ReadonlyMap<string, string>,
): string {
  const what = budget.provider ? providers.get(budget.provider) ?? budget.provider : 'All cloud models';
  const who = budget.principal
    ? callers.get(budget.principal) ?? budget.principal
    : budget.user
      ? `keys of ${budget.user}`
      : 'everyone';
  return `${what}, ${who}`;
}

export function timeText(iso: string): string {
  const time = new Date(iso);
  return Number.isNaN(time.getTime()) ? iso : time.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}
