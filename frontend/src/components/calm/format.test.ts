import { describe, expect, it } from 'vitest';
import { describeTokens, formatTokenCount, formatTokens } from './format';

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

  it('shows small counts as they are', () => {
    expect(formatTokens(1000)).toBe('1000');
    expect(formatTokens(512)).toBe('512');
  });
});

describe('describeTokens', () => {
  it('states the exact count beside the short form', () => {
    expect(describeTokens(1048576)).toBe(`1M tokens (${formatTokenCount(1048576)})`);
    expect(describeTokens(12000)).toBe(`~11.7K tokens (${formatTokenCount(12000)})`);
  });

  it('does not repeat a count that is already exact', () => {
    expect(describeTokens(512)).toBe('512 tokens');
  });
});
