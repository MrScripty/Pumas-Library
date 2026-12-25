import type { ModelPricing, Price, ProviderStatus, RemoteCatalogEntry } from '@pumas/desktop-contract';

const STATE_TEXT: Record<ProviderStatus['state'], string> = {
  reachable: 'Connected',
  missing_credential: 'Needs an API key',
  rate_limited: 'Asked to wait',
  provider_error: 'Not reachable',
  unknown: 'Not read yet',
};

export function stateText(status: ProviderStatus): string {
  return STATE_TEXT[status.state];
}

const UNIT_TEXT: Record<Price['unit'], string> = {
  input_token: 'input tokens',
  cached_input_token: 'cached input tokens',
  cache_write_token: 'cache write tokens',
  cache_storage_token_hour: 'cached tokens per hour',
  output_token: 'output tokens',
  reasoning_token: 'reasoning tokens',
  input_image: 'input image',
  output_image: 'output image',
  web_search: 'web search',
  request: 'request',
};

export function unitText(unit: Price['unit']): string {
  return UNIT_TEXT[unit];
}

/** The backend's exact decimal with its currency; never rounded. */
export function money(amount: string, currency: string): string {
  let symbol = `${currency} `;
  try {
    symbol = new Intl.NumberFormat('en-US', { style: 'currency', currency, currencyDisplay: 'symbol' })
      .formatToParts(0)
      .find((part) => part.type === 'currency')?.value ?? symbol;
  } catch {
    // An unknown currency keeps its code.
  }
  return `${symbol}${amount}`;
}

export function priceText(price: Price, currency: string): string {
  const per = price.per === 1 ? 'per' : `per ${price.per.toLocaleString('en-US')}`;
  return `${money(price.amount, currency)} ${per} ${unitText(price.unit)}`;
}

/** The one-line price of a model, or `null` when there is none. */
export function headlineText(entry: RemoteCatalogEntry): string | null {
  const { pricing, headline_price: headline } = entry;
  if (!pricing) return null;
  if (pricing.source === 'free') return 'Free';
  const parts = [
    headline?.input && `${money(headline.input.amount, pricing.currency)} in`,
    headline?.output && `${money(headline.output.amount, pricing.currency)} out`,
  ].filter(Boolean);
  if (parts.length > 0) return parts.join(' / ');
  return headline?.other ? priceText(headline.other, pricing.currency) : 'See prices';
}

/** When the oldest shown price was read, if one could not be read again. */
export function oldSince(entry: RemoteCatalogEntry): string | null {
  const { pricing, headline_price: headline } = entry;
  const readings = [headline?.input, headline?.output, headline?.other].map((price) => price?.old?.observed_at);
  if (pricing?.stale_reason) readings.push(pricing.observed_at);
  return readings
    .filter((at) => at !== undefined)
    .reduce<string | null>((oldest, at) => (oldest && Date.parse(oldest) <= Date.parse(at) ? oldest : at), null);
}

/** What the row must say beside a price, so that it passes for no more. */
export function priceNotes(entry: RemoteCatalogEntry): string {
  const old = oldSince(entry);
  return [
    entry.pricing?.source === 'owner' && 'your price',
    entry.headline_price?.varies && 'varies',
    entry.pricing?.unread?.length && 'partly read',
    old && `old, read ${ageText(old)}`,
  ].filter(Boolean).join(' · ');
}

const SOURCE_TEXT: Record<ModelPricing['source'], string> = {
  catalog: 'from its model list',
  price_list: 'from its price page',
  free: 'the provider charges nothing',
  owner: 'entered by you',
};

export function sourceText(source: ModelPricing['source']): string {
  return SOURCE_TEXT[source];
}

/** `text` as the start of a line. */
export function sentence(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

const AGES: readonly [Intl.RelativeTimeFormatUnit, number][] = [
  ['day', 86_400],
  ['hour', 3600],
  ['minute', 60],
];

/** How long ago, in words; the exact time belongs in a tooltip. */
export function ageText(iso: string, now: number = Date.now()): string {
  const seconds = Math.round((now - new Date(iso).getTime()) / 1000);
  if (Number.isNaN(seconds)) return iso;
  const format = new Intl.RelativeTimeFormat('en', { numeric: 'auto' });
  for (const [unit, size] of AGES) {
    if (Math.abs(seconds) >= size) return format.format(-Math.trunc(seconds / size), unit);
  }
  return 'just now';
}
