import { describe, expect, it } from 'vitest';
import { describeTokens, formatTokenCount, formatTokens } from './format';

describe('formatTokens', () => {
  it('uses M for mebi-token multiples and K below', () => {
    expect(formatTokens(1048576)).toBe('1M');
    expect(formatTokens(2097152)).toBe('2M');
    expect(formatTokens(262144)).toBe('256K');
    expect(formatTokens(131072)).toBe('128K');
    expect(formatTokens(8192)).toBe('8K');
    expect(formatTokens(2048)).toBe('2K');
  });

  it('keeps exact halves and quarters short', () => {
    expect(formatTokens(1572864)).toBe('1.5M');
    expect(formatTokens(1310720)).toBe('1.25M');
  });

  it('gives the grouped count wherever the binary form would not be exact', () => {
    expect(formatTokens(100000)).toBe('100,000');
    expect(formatTokens(1000000)).toBe('1,000,000');
    // A fraction of K, even an exact one, reads oddly for a typed count.
    expect(formatTokens(32000)).toBe('32,000');
    expect(formatTokens(1536)).toBe('1,536');
    // Whole K, but not exact in M.
    expect(formatTokens(1363968)).toBe('1,363,968');
    expect(formatTokens(2098176)).toBe('2,098,176');
    expect(formatTokens(1048575)).toBe('1,048,575');
  });

  it('shows small counts grouped like the rest', () => {
    expect(formatTokens(1000)).toBe('1,000');
    expect(formatTokens(512)).toBe('512');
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
