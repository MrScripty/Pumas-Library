import { describe, expect, it } from 'vitest';
import type { ModelPricing, Price, RemoteCatalogEntry } from '@pumas/desktop-contract';
import { EVERYTHING, matching, offered, offerOf, type CatalogChoice } from './catalogView';

const PRICING: ModelPricing = { source: 'catalog', currency: 'USD', observed_at: '2026-12-25T10:00:00Z', prices: [] };

function model(id: string, facts: Partial<RemoteCatalogEntry> = {}): RemoteCatalogEntry {
  return { id: `lab:${id}`, provider_model_id: id, free: false, ...facts };
}

function priced(id: string, input: string | null, output: string | null, facts: Partial<RemoteCatalogEntry> = {}) {
  const price = (unit: Price['unit'], amount: string | null) => (amount === null ? null : { unit, per: 1_000_000, amount });
  return model(id, {
    pricing: PRICING,
    headline_price: { input: price('input_token', input), output: price('output_token', output), varies: false },
    ...facts,
  });
}

const ids = (models: readonly RemoteCatalogEntry[], choice: Partial<CatalogChoice>) =>
  matching(models, { ...EVERYTHING, ...choice }).models.map((found) => found.provider_model_id);

describe('catalog view', () => {
  const song = model('song', {
    pricing: PRICING,
    headline_price: { other: { unit: 'request', per: 1, amount: '0.08' }, varies: false },
  });
  const models = [
    model('none'),
    song,
    priced('dear', '10', '30'),
    priced('small-number', '0.9', '12'),
    priced('tie-dearer', '2', '9'),
    priced('tie-cheaper', '2', '8'),
    priced('free', '0', '0', { free: true }),
    priced('half', null, '1'),
  ];

  it('sorts by amount, not by text: free, by this price, priced otherwise, then unpriced', () => {
    expect(ids(models, { sort: 'input' })).toEqual([
      'free', 'small-number', 'tie-cheaper', 'tie-dearer', 'dear', 'song', 'half', 'none',
    ]);
    expect(ids(models, { sort: 'output' })).toEqual([
      'free', 'half', 'tie-cheaper', 'tie-dearer', 'small-number', 'dear', 'song', 'none',
    ]);
  });

  it('keeps the provider’s order until asked, and does not change the catalog', () => {
    const before = models.map((entry) => entry.id);
    expect(ids(models, {})).toEqual(models.map((entry) => entry.provider_model_id));
    ids(models, { sort: 'input' });
    expect(models.map((entry) => entry.id)).toEqual(before);
  });

  it('takes the backend’s word for what is free', () => {
    expect(ids([...models, priced('zero-but-charged', '0', '0')], { free: true })).toEqual(['free']);
  });

  it('puts the newest and the longest first, and those that say neither last', () => {
    const some = [model('a'), model('b', { created: 1, context_length: 9 }), model('c', { created: 2, context_length: 8 })];
    expect(ids(some, { sort: 'newest' })).toEqual(['c', 'b', 'a']);
    expect(ids(some, { sort: 'context' })).toEqual(['b', 'c', 'a']);
  });

  it('filters by what goes in and comes out, and counts what nobody can tell', () => {
    const some = [
      model('chat', { input_modalities: ['text'], output_modalities: ['text'] }),
      model('sees', { input_modalities: ['text', 'image'], output_modalities: ['text'] }),
      model('draws', { input_modalities: ['text', 'image'], output_modalities: ['image'] }),
      model('silent'),
      model('half', { output_modalities: ['image'] }),
    ];
    const seen = matching(some, { ...EVERYTHING, takes: 'image', makes: 'text' });
    expect(seen.models.map((found) => found.provider_model_id)).toEqual(['sees']);
    // "half" makes images, so it is no match whatever it takes.
    expect(seen.unstated).toBe(1);
    expect(matching(some, EVERYTHING).unstated).toBe(0);
  });

  it('offers only what divides the catalog', () => {
    expect(offerOf([model('a'), model('b')])).toEqual({ free: false, takes: [], makes: [], sorts: ['listed'] });
    const all = offerOf([
      priced('a', '1', '2', { input_modalities: ['image', 'text'], output_modalities: ['text'] }),
      priced('b', '0', '0', { free: true, created: 1, context_length: 1 }),
    ]);
    expect(all).toEqual({
      free: true, takes: ['text', 'image'], makes: [], sorts: ['listed', 'input', 'output', 'newest', 'context'],
    });
    expect(offerOf([priced('b', '0', '0', { free: true })]).free).toBe(false);
  });

  it('drops a choice the catalog no longer offers', () => {
    const chosen: CatalogChoice = { query: 'x', free: true, takes: 'image', makes: 'text', sort: 'input' };
    expect(offered(chosen, offerOf([model('a')]))).toEqual({ ...EVERYTHING, query: 'x' });
  });
});
