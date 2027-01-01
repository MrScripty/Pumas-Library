import type { Price, RemoteCatalogEntry, RemoteModality } from '@pumas/desktop-contract';

export type CatalogSort = 'listed' | 'input' | 'output' | 'newest' | 'context';

/** What of a catalog to show, and in what order. */
export interface CatalogChoice {
  query: string;
  free: boolean;
  takes: RemoteModality | '';
  makes: RemoteModality | '';
  sort: CatalogSort;
}

export const EVERYTHING: CatalogChoice = { query: '', free: false, takes: '', makes: '', sort: 'listed' };

export const MODALITY_TEXT: Record<RemoteModality, string> = {
  text: 'Text',
  image: 'Images',
  audio: 'Audio',
  video: 'Video',
  vector: 'Embeddings',
  json: 'Scores or decisions',
};

const MODALITIES = Object.keys(MODALITY_TEXT) as RemoteModality[];

export const SORT_TEXT: Record<CatalogSort, string> = {
  listed: 'Provider’s order',
  input: 'Lowest input price',
  output: 'Lowest output price',
  newest: 'Newest',
  context: 'Longest context',
};

const SORTS = Object.keys(SORT_TEXT) as CatalogSort[];

/** The choices that divide this catalog. A fact no model states offers none. */
export interface CatalogOffer {
  free: boolean;
  takes: readonly RemoteModality[];
  makes: readonly RemoteModality[];
  sorts: readonly CatalogSort[];
}

export function offerOf(models: readonly RemoteCatalogEntry[]): CatalogOffer {
  const stated = (list: (model: RemoteCatalogEntry) => readonly RemoteModality[] | null | undefined) => {
    const found = new Set(models.flatMap((model) => list(model) ?? []));
    return found.size > 1 ? MODALITIES.filter((modality) => found.has(modality)) : [];
  };
  const some: Record<CatalogSort, boolean> = {
    listed: true,
    input: models.some((model) => model.headline_price?.input),
    output: models.some((model) => model.headline_price?.output),
    newest: models.some((model) => model.created),
    context: models.some((model) => model.context_length),
  };
  return {
    free: models.some((model) => model.free) && !models.every((model) => model.free),
    takes: stated((model) => model.input_modalities),
    makes: stated((model) => model.output_modalities),
    sorts: SORTS.filter((sort) => some[sort]),
  };
}

/** `choice` without what `offer` no longer has, so that nothing unseen filters. */
export function offered(choice: CatalogChoice, offer: CatalogOffer): CatalogChoice {
  return {
    ...choice,
    free: choice.free && offer.free,
    takes: choice.takes && offer.takes.includes(choice.takes) ? choice.takes : '',
    makes: choice.makes && offer.makes.includes(choice.makes) ? choice.makes : '',
    sort: offer.sorts.includes(choice.sort) ? choice.sort : 'listed',
  };
}

/** For order only. What is shown is the backend's exact decimal. */
function amount(price: Price | null | undefined): number | null {
  return price ? Number(price.amount) / price.per : null;
}

/**
 * Where a model stands by price, as [group, price, the other price]. Free
 * ones come first, then those with this price, then those priced otherwise,
 * such as per image, and at the end those without a price.
 */
function byPrice(model: RemoteCatalogEntry, first: 'input' | 'output'): number[] {
  const headline = model.headline_price;
  const price = amount(headline?.[first]);
  const other = amount(headline?.[first === 'input' ? 'output' : 'input']);
  if (model.free) return [0];
  if (price !== null) return [1, price, other ?? Infinity];
  return model.pricing ? [2] : [3];
}

const ORDER: Record<Exclude<CatalogSort, 'listed'>, (model: RemoteCatalogEntry) => number[]> = {
  input: (model) => byPrice(model, 'input'),
  output: (model) => byPrice(model, 'output'),
  newest: (model) => [-(model.created ?? 0)],
  context: (model) => [-(model.context_length ?? 0)],
};

function compare(left: readonly number[], right: readonly number[]): number {
  for (const [at, value] of left.entries()) {
    const other = right[at];
    if (other !== undefined && value !== other) return value < other ? -1 : 1;
  }
  return 0;
}

export interface CatalogMatches {
  models: readonly RemoteCatalogEntry[];
  /** Left out only because the provider does not say what they take or make. */
  unstated: number;
}

export function matching(models: readonly RemoteCatalogEntry[], choice: CatalogChoice): CatalogMatches {
  const wanted = choice.query.trim().toLowerCase();
  let unstated = 0;
  const found = models.filter((model) => {
    const named = !wanted
      || model.provider_model_id.toLowerCase().includes(wanted)
      || Boolean(model.name?.toLowerCase().includes(wanted));
    if (!named || (choice.free && !model.free)) return false;
    const has = [
      choice.takes && (model.input_modalities?.includes(choice.takes) ?? null),
      choice.makes && (model.output_modalities?.includes(choice.makes) ?? null),
    ];
    if (has.includes(false)) return false;
    if (!has.includes(null)) return true;
    unstated += 1;
    return false;
  });
  if (choice.sort === 'listed') return { models: found, unstated };
  const order = ORDER[choice.sort];
  const sorted = found
    .map((model) => ({ model, key: order(model) }))
    .sort((left, right) => compare(left.key, right.key))
    .map(({ model }) => model);
  return { models: sorted, unstated };
}
