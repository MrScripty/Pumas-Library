import { useDeferredValue, useMemo, useState } from 'react';
import { ChevronRight, Search } from 'lucide-react';
import type { ModelPricing, OwnerPriceMode, RemoteCatalogEntry, RemoteProviderView } from '@pumas/desktop-contract';
import { useRemoteCatalog, type ProviderChange } from '../../../hooks/useRemoteProviders';
import { ExternalLink } from '../../ui/ExternalLink';
import { TryPanel } from '../TryPanel';
import { RemoteBadge } from './RemoteBadge';
import { FormResult, useAction } from './FormResult';
import { CatalogControls } from './CatalogControls';
import { EVERYTHING, matching, offered, offerOf, type CatalogChoice } from './catalogView';
import { ageText, headlineText, priceNotes, priceText, sentence, sourceText } from './cloudText';

/** Rows drawn at first and with each "Show more"; every model stays searchable. */
const PAGE = 100;

interface CatalogProps {
  provider: RemoteProviderView;
  busy: boolean;
  change: (wanted: ProviderChange) => Promise<string | null>;
  /** What is granted. What can be tried is asked again when it changes. */
  access: string | undefined;
  /** A model was tried, which can cost money. */
  onTried: () => void;
}

export function ProviderCatalog({ provider, busy, change, access, onTried }: CatalogProps) {
  const version = JSON.stringify([provider.catalog_observed_at, provider.status, provider.pricing_failure]);
  const { catalog, error, reload } = useRemoteCatalog(provider.id, version);
  const [chosen, setChosen] = useState<CatalogChoice>(EVERYTHING);
  const [shown, setShown] = useState(PAGE);
  const models = useMemo(() => catalog?.models ?? [], [catalog]);
  const offer = useMemo(() => offerOf(models), [models]);
  const choice = useMemo(() => offered(chosen, offer), [chosen, offer]);
  const wanted = useDeferredValue(choice);
  const { models: matches, unstated } = useMemo(() => matching(models, wanted), [models, wanted]);
  const choose = (next: Partial<CatalogChoice>) => {
    setChosen((current) => ({ ...current, ...next }));
    setShown(PAGE);
  };

  return (
    <section className="section" aria-labelledby="cloud-models-h" data-testid="cloud-models">
      <div className="sec-h">
        <h2 id="cloud-models-h">Models</h2>
        <p>Prices are per million tokens unless they say otherwise</p>
        {catalog && catalog.models.length > 0 && (
          <label className="search end">
            <Search className="i sm" aria-hidden="true" />
            <input
              type="search"
              value={choice.query}
              placeholder="Search"
              aria-label={`Search ${provider.display_name} models`}
              data-testid="cloud-search"
              onChange={(event) => choose({ query: event.target.value })}
            />
          </label>
        )}
      </div>
      {models.length > 0 && (
        <CatalogControls
          choice={choice}
          offer={offer}
          count={{ matches: matches.length, all: models.length, unstated }}
          onChange={choose}
        />
      )}
      {error && <p className="message error" role="alert">{error}</p>}
      {!catalog ? (
        !error && <p className="note" role="status">Loading…</p>
      ) : matches.length === 0 ? (
        <p className="note" role="status">
          {models.length > 0
            ? 'No model matches.'
            : catalog.observed_at ? 'The provider lists no models.' : 'No models have been read yet.'}
        </p>
      ) : (
        <ul className="list">
          {matches.slice(0, shown).map((entry) => (
            <CatalogRow
              key={entry.id}
              entry={entry}
              provider={provider}
              busy={busy}
              access={access}
              onTried={onTried}
              setOwnerPrice={async (price) => {
                const refusal = await change({ owner_prices: { [entry.provider_model_id]: price } });
                if (refusal === null) reload();
                return refusal;
              }}
            />
          ))}
        </ul>
      )}
      {matches.length > shown && (
        <button type="button" className="btn" style={{ marginTop: 12 }} onClick={() => setShown((count) => count + PAGE)}>
          Show more ({matches.length - shown} left)
        </button>
      )}
    </section>
  );
}

type OwnerPriceInput = NonNullable<NonNullable<ProviderChange['owner_prices']>[string]>;

interface RowProps {
  entry: RemoteCatalogEntry;
  provider: RemoteProviderView;
  busy: boolean;
  access: string | undefined;
  onTried: () => void;
  setOwnerPrice: (price: OwnerPriceInput | null) => Promise<string | null>;
}

function CatalogRow({ entry, provider, busy, access, onTried, setOwnerPrice }: RowProps) {
  const [open, setOpen] = useState(false);
  const price = headlineText(entry);
  const notes = priceNotes(entry);
  const modalities = [entry.input_modalities, entry.output_modalities]
    .map((list) => list?.join(', '))
    .filter(Boolean)
    .join(' → ');
  return (
    <li data-testid="cloud-model">
      <details className="cloud-model" onToggle={(event) => setOpen(event.currentTarget.open)}>
        <summary>
          <span className="chev"><ChevronRight className="i sm" aria-hidden="true" /></span>
          <span className="name">
            <span className="n1">{entry.name ?? entry.provider_model_id}</span>
            <span className="n2">
              {[
                entry.name && entry.provider_model_id,
                entry.context_length && `${entry.context_length.toLocaleString('en-US')} tokens`,
                modalities,
              ].filter(Boolean).join(' · ')}
            </span>
          </span>
          {entry.lifecycle && entry.lifecycle !== 'active' && <span className="warn-text">{entry.lifecycle}</span>}
          <span className="cloud-price" data-testid="cloud-price">
            {price ?? <span className="note">No price</span>}
            {notes && <small>{notes}</small>}
          </span>
          <RemoteBadge provider={provider.display_name} />
        </summary>
        {open && <ModelDetails entry={entry} provider={provider} busy={busy} access={access} onTried={onTried} setOwnerPrice={setOwnerPrice} />}
      </details>
    </li>
  );
}

function ModelDetails({ entry, provider, busy, access, onTried, setOwnerPrice }: RowProps) {
  const { pricing, provider_pricing: replaced } = entry;
  const isOwners = pricing?.source === 'owner';
  return (
    <div className="cloud-details" data-testid="cloud-model-details">
      {pricing && <PricingDetails pricing={pricing} />}
      {isOwners && replaced && (
        <div className="cloud-details-provider" data-testid="cloud-provider-pricing">
          <p>The provider’s own price, not used:</p>
          <PricingDetails pricing={replaced} />
        </div>
      )}
      {(!pricing || (isOwners && !replaced)) && (
        <p className="note" data-testid="cloud-price-reason">
          {entry.pricing_reason ?? 'The provider gives no price.'}
        </p>
      )}
      {entry.expires_at && <p className="note">Offered until {entry.expires_at}</p>}
      {provider.price_source !== 'free' && (
        <OwnerPriceForm entry={entry} currency={provider.currency} busy={busy} setOwnerPrice={setOwnerPrice} />
      )}
      <TryPanel key={access} model={entry.id} profile={provider.id} onRun={onTried} />
    </div>
  );
}

function PricingDetails({ pricing }: { pricing: ModelPricing }) {
  return (
    <>
      {pricing.stale_reason && (
        <p className="warn-text" data-testid="cloud-price-stale">
          These are the last prices Pumas could read: {pricing.stale_reason}
        </p>
      )}
      {pricing.prices.length > 0 && (
        <ul>
          {pricing.prices.map((price) => (
            <li key={JSON.stringify([price.unit, price.condition])}>
              {priceText(price, pricing.currency)}
              {price.condition && <span className="note"> {price.condition.description}</span>}
              {price.old && (
                <span className="warn-text" data-testid="cloud-price-old">
                  {` old, read ${ageText(price.old.observed_at)}: ${price.old.reason}`}
                </span>
              )}
            </li>
          ))}
        </ul>
      )}
      <p className="note" data-testid="cloud-price-source">
        {pricing.source_url
          ? <ExternalLink href={pricing.source_url}>{sentence(sourceText(pricing.source))}</ExternalLink>
          : sentence(sourceText(pricing.source))}
        {`, ${ageText(pricing.observed_at)} (${new Date(pricing.observed_at).toLocaleString()})`}
      </p>
      {pricing.unread && pricing.unread.length > 0 && (
        <p className="warn-text" data-testid="cloud-price-unread">Not read: {pricing.unread.join('; ')}</p>
      )}
    </>
  );
}

/** The owner's own price: always, or only while the provider's cannot be read. */
function OwnerPriceForm({ entry, currency, busy, setOwnerPrice }: Omit<RowProps, 'provider' | 'access' | 'onTried'> & { currency: string }) {
  const saved = entry.owner_price;
  const savedAmount = (unit: 'input_token' | 'output_token') =>
    saved?.prices.find((price) => price.unit === unit)?.amount ?? '';
  const [input, setInput] = useState(savedAmount('input_token'));
  const [output, setOutput] = useState(savedAmount('output_token'));
  const [mode, setMode] = useState<OwnerPriceMode>(saved?.mode ?? 'fallback');
  const action = useAction(`${entry.id}/price`, setOwnerPrice);
  // Prices in units this form has no field for stay as they are.
  const others = (saved?.prices ?? []).filter(({ unit }) => unit !== 'input_token' && unit !== 'output_token');
  const prices = [
    { unit: 'input_token' as const, amount: input.trim() },
    { unit: 'output_token' as const, amount: output.trim() },
    ...others.map(({ unit, amount }) => ({ unit, amount })),
  ].filter((price) => price.amount);
  return (
    <form
      className="enrol-row"
      aria-label={`Your price for ${entry.name ?? entry.provider_model_id}`}
      onChange={action.edited}
      onSubmit={(event) => {
        event.preventDefault();
        void action.run({ mode, prices }, 'Saved.');
      }}
    >
      <label className="cloud-own">
        <span className="lbl">Your input price ({currency} per 1M tokens)</span>
        <input className="input" inputMode="decimal" value={input} data-testid="cloud-own-input" onChange={(event) => setInput(event.target.value)} />
      </label>
      <label className="cloud-own">
        <span className="lbl">Your output price ({currency} per 1M tokens)</span>
        <input className="input" inputMode="decimal" value={output} data-testid="cloud-own-output" onChange={(event) => setOutput(event.target.value)} />
      </label>
      <label className="cloud-own">
        <span className="lbl">Use it</span>
        <select className="input" value={mode} onChange={(event) => setMode(event.target.value as OwnerPriceMode)}>
          <option value="fallback">When there is no current price</option>
          <option value="override">Always</option>
        </select>
      </label>
      <button type="submit" className="btn" data-testid="cloud-own-save" disabled={busy || prices.length === 0}>
        Save
      </button>
      {saved && (
        <button type="button" className="btn quiet" data-testid="cloud-own-remove" disabled={busy} onClick={() => {
          void action.run(null, 'Removed.').then((removed) => {
            if (!removed) return;
            setInput('');
            setOutput('');
            setMode('fallback');
          });
        }}>
          Remove
        </button>
      )}
      {others.length > 0 && (
        <p className="note">Also yours: {others.map((price) => priceText(price, currency)).join(', ')}</p>
      )}
      <FormResult action={action} />
    </form>
  );
}
