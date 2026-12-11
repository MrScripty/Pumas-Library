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
 * with three significant digits (12000 → "~11.7K", 1000000 → "~977K"), or
 * whole units from 1000 up; a count that rounds to the next unit is shown
 * in it (1048575 → "~1M"). Below 1024 the count is shown as is.
 */
export function formatTokens(tokens: number): string {
  const index = TOKEN_UNITS.findIndex((candidate) => tokens >= candidate.size);
  const unit = TOKEN_UNITS[index];
  if (!unit) {
    return String(tokens);
  }
  const value = tokens / unit.size;
  if (Number.isInteger(value * 100)) {
    return `${value}${unit.suffix}`;
  }
  const rounded = value < 1000 ? Number(value.toPrecision(3)) : Math.round(value);
  const larger = TOKEN_UNITS[index - 1];
  if (larger && rounded >= larger.size / unit.size) {
    return `~1${larger.suffix}`;
  }
  return `~${rounded}${unit.suffix}`;
}

/**
 * The exact count with digit grouping, such as "1,048,576". The grouping is
 * fixed rather than the user's locale so the count shown is one the context
 * field accepts back (it reads commas as grouping).
 */
export function formatTokenCount(tokens: number): string {
  return tokens.toLocaleString('en-US');
}

/**
 * A context length in one short, exact form: the binary short form for a
 * whole number of K ("1M", "128K", "1.5M"), otherwise the grouped count
 * ("100,000", "32,000"), so a count the user typed is never shown as an
 * approximation or an odd fraction ("31.25K").
 */
export function formatTokensExact(tokens: number): string {
  const short = formatTokens(tokens);
  // A whole number of K can still be inexact in M (1332K is "~1.3M").
  const exact = (tokens < 1024 || tokens % 1024 === 0) && !short.startsWith('~');
  return exact ? short : formatTokenCount(tokens);
}

/**
 * A context length stated without ambiguity or approximation:
 * "1M tokens (1,048,576)" for a binary round count, and just the count when
 * that is the exact form already ("100,000 tokens", "512 tokens").
 */
export function describeTokens(tokens: number): string {
  const short = formatTokensExact(tokens);
  const count = formatTokenCount(tokens);
  return short === count || short === String(tokens) ? `${short} tokens` : `${short} tokens (${count})`;
}
