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
 * Context tokens, short, in the binary units model headers use:
 * 8192 → "8K", 262144 → "256K", 1048576 → "1M", 1572864 → "1.5M".
 * A count the unit does not divide to two decimals is marked approximate
 * with three significant digits: 12000 → "~11.7K", 1000000 → "~977K".
 * Below 1024 the count is shown as is.
 */
export function formatTokens(tokens: number): string {
  const unit = TOKEN_UNITS.find((candidate) => tokens >= candidate.size);
  if (!unit) {
    return String(tokens);
  }
  const value = tokens / unit.size;
  if (Number.isInteger(value * 100)) {
    return `${value}${unit.suffix}`;
  }
  return `~${Number(value.toPrecision(3))}${unit.suffix}`;
}

/** The exact count with digit grouping, such as "1,048,576". */
export function formatTokenCount(tokens: number): string {
  return tokens.toLocaleString();
}

/**
 * A context length stated without ambiguity: "1M tokens (1,048,576)", or
 * "512 tokens" when the short form is already exact.
 */
export function describeTokens(tokens: number): string {
  const short = formatTokens(tokens);
  return short === String(tokens) ? `${short} tokens` : `${short} tokens (${formatTokenCount(tokens)})`;
}
