const GIB = 1024 ** 3;

/** Bytes as the calm GUI shows memory and file sizes: "5.0 GB", "24 GB". */
export function formatGb(bytes: number): string {
  const gb = bytes / GIB;
  return `${gb < 10 ? gb.toFixed(1) : Math.round(gb).toString()} GB`;
}

const TOKEN_UNITS = [
  { size: 1024 ** 2, suffix: 'M' },
  { size: 1024, suffix: 'K' },
] as const;

/**
 * The exact count with digit grouping, such as "1,048,576". The grouping is
 * fixed rather than the user's locale so the count shown is one the context
 * field accepts back (it reads commas as grouping).
 */
export function formatTokenCount(tokens: number): string {
  return tokens.toLocaleString('en-US');
}

/**
 * A context length in one short, exact form, never an approximation: the
 * binary unit model headers use when it is exact for a whole number of K
 * (8192 → "8K", 262144 → "256K", 1048576 → "1M", 1572864 → "1.5M"),
 * otherwise the grouped count (100000 → "100,000", 32000 → "32,000",
 * 1363968 → "1,363,968", 512 → "512").
 */
export function formatTokens(tokens: number): string {
  if (tokens >= 1024 && tokens % 1024 === 0) {
    const unit = TOKEN_UNITS.find((candidate) => tokens >= candidate.size);
    const value = unit ? tokens / unit.size : 0;
    if (unit && Number.isInteger(value * 100)) {
      return `${value}${unit.suffix}`;
    }
  }
  return formatTokenCount(tokens);
}

/**
 * A context length stated without ambiguity or approximation:
 * "1M tokens (1,048,576)" for a binary round count, and just the count when
 * that is the exact form already ("100,000 tokens", "512 tokens").
 */
export function describeTokens(tokens: number): string {
  const short = formatTokens(tokens);
  const count = formatTokenCount(tokens);
  return short === count ? `${short} tokens` : `${short} tokens (${count})`;
}
