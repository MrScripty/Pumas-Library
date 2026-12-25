import { describe, expect, it } from 'vitest';
import { ageText, money, priceText } from './cloudText';

describe('cloud text', () => {
  it('keeps the backend’s exact decimal', () => {
    expect(money('0.000000125', 'USD')).toBe('$0.000000125');
    expect(money('1.10', 'EUR')).toBe('€1.10');
    expect(money('1.10', 'CAD')).toBe('CA$1.10');
    expect(money('3', 'not-a-currency')).toBe('not-a-currency 3');
  });

  it('states the unit a price is for', () => {
    expect(priceText({ unit: 'input_token', per: 1_000_000, amount: '2' }, 'USD')).toBe('$2 per 1,000,000 input tokens');
    expect(priceText({ unit: 'request', per: 1, amount: '0.01' }, 'USD')).toBe('$0.01 per request');
  });

  it('tells how old a reading is', () => {
    const now = Date.parse('2026-12-25T12:00:00Z');
    expect(ageText('2026-12-25T11:59:30Z', now)).toBe('just now');
    expect(ageText('2026-12-25T11:15:00Z', now)).toBe('45 minutes ago');
    expect(ageText('2026-12-22T11:00:00Z', now)).toBe('3 days ago');
    expect(ageText('nonsense', now)).toBe('nonsense');
  });
});
