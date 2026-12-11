import { describe, expect, it } from 'vitest';
import { describeTokens, formatTokenCount, formatTokens, formatTokensExact } from './format';

describe('formatTokens', () => {
  it('uses M for mebi-token multiples and K below', () => {
    expect(formatTokens(1048576)).toBe('1M');
    expect(formatTokens(2097152)).toBe('2M');
    expect(formatTokens(262144)).toBe('256K');
    expect(formatTokens(8192)).toBe('8K');
    expect(formatTokens(2048)).toBe('2K');
  });

  it('keeps exact halves and quarters short', () => {
    expect(formatTokens(1572864)).toBe('1.5M');
    expect(formatTokens(1310720)).toBe('1.25M');
    expect(formatTokens(1536)).toBe('1.5K');
  });

  it('marks counts the unit does not divide as approximate, in three digits', () => {
    expect(formatTokens(12000)).toBe('~11.7K');
    expect(formatTokens(1000000)).toBe('~977K');
    expect(formatTokens(2000000)).toBe('~1.91M');
  });

  it('rounds whole units from 1000 and moves a count that rounds to 1024K up to M', () => {
    expect(formatTokens(1030000)).toBe('~1006K');
    expect(formatTokens(1048000)).toBe('~1023K');
    expect(formatTokens(1048575)).toBe('~1M');
  });

  it('shows small counts as they are', () => {
    expect(formatTokens(1000)).toBe('1000');
    expect(formatTokens(512)).toBe('512');
  });
});

describe('formatTokensExact', () => {
  it('keeps the short form when it is exact and the grouped count otherwise', () => {
    expect(formatTokensExact(1048576)).toBe('1M');
    expect(formatTokensExact(131072)).toBe('128K');
    expect(formatTokensExact(100000)).toBe('100,000');
    expect(formatTokensExact(32000)).toBe('32,000');
    expect(formatTokensExact(512)).toBe('512');
    expect(formatTokensExact(1000)).toBe('1,000');
    expect(formatTokensExact(1572864)).toBe('1.5M');
    // Whole K, but not exact in M.
    expect(formatTokensExact(1363968)).toBe('1,363,968');
    expect(formatTokensExact(2098176)).toBe('2,098,176');
  });
});

describe('describeTokens', () => {
  it('states the exact count beside the short form, grouped the way the context field reads it', () => {
    expect(describeTokens(1048576)).toBe('1M tokens (1,048,576)');
    expect(formatTokenCount(1048576)).toBe('1,048,576');
    expect(describeTokens(12000)).toBe('12,000 tokens');
    expect(describeTokens(100000)).toBe('100,000 tokens');
    expect(describeTokens(1000000)).toBe('1,000,000 tokens');
  });

  it('does not repeat a count that is already exact', () => {
    expect(describeTokens(512)).toBe('512 tokens');
    expect(describeTokens(1000)).toBe('1,000 tokens');
  });
});
