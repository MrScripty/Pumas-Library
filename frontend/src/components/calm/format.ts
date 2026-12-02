const GIB = 1024 ** 3;

/** Bytes as the calm GUI shows memory and file sizes: "5.0 GB", "24 GB". */
export function formatGb(bytes: number): string {
  const gb = bytes / GIB;
  return `${gb < 10 ? gb.toFixed(1) : Math.round(gb).toString()} GB`;
}

/** Context tokens: 8192 → "8K", 131072 → "128K", 1000 → "1000". */
export function formatTokens(tokens: number): string {
  return tokens >= 1024 && tokens % 1024 === 0 ? `${tokens / 1024}K` : String(tokens);
}
