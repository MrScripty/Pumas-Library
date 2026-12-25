import { useDeferredValue, useMemo, useState } from 'react';
import { ChevronRight, Search } from 'lucide-react';
import type { OwnerPriceMode, RemoteCatalogEntry, RemoteProviderView } from '@pumas/desktop-contract';
import { useRemoteCatalog, type ProviderChange } from '../../../hooks/useRemoteProviders';
import { ExternalLink } from '../../ui/ExternalLink';
import { RemoteBadge } from './RemoteBadge';
import { ageText, headlineText, oldSince, priceText, sentence, sourceText } from './cloudText';

/** Rows drawn at first and with each "Show more"; every model stays searchable. */
const PAGE = 100;

interface CatalogProps {
  provider: RemoteProviderView;
  busy: boolean;
  change: (wanted: ProviderChange) => Promise<boolean>;
}

export function ProviderCatalog({ provider, busy, change }: CatalogProps) {
  const version = JSON.stringify([provider.catalog_observed_at, provider.status, provider.pricing_failure]);
  const { catalog, error, reload } = useRemoteCatalog(provider.id, version);
  const [query, setQuery] = useState('');
  const [shown, setShown] = useState(PAGE);
  const wanted = useDeferredValue(query.trim().toLowerCase());
  const matches = useMemo(
    () => (catalog?.models ?? []).filter(
      (model) => !wanted
        || model.provider_model_id.toLowerCase().includes(wanted)
        || Boolean(model.name?.toLowerCase().includes(wanted)),
    ),
    [catalog, wanted],
  );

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
              value={query}
              placeholder="Search"
              aria-label={`Search ${provider.display_name} models`}
              data-testid="cloud-search"
              onChange={(event) => {
                setQuery(event.target.value);
                setShown(PAGE);
              }}
            />
          </label>
        )}
      </div>
      {error && <p className="message error" role="alert">{error}</p>}
      {!catalog ? (
        !error && <p className="note" role="status">Loading…</p>
      ) : matches.length === 0 ? (
        <p className="note" role="status">{wanted ? 'No model matches.' : 'No models have been read yet.'}</p>
      ) : (
        <ul className="list">
          {matches.slice(0, shown).map((entry) => (
            <CatalogRow
              key={entry.id}
              entry={entry}
              provider={provider}
              busy={busy}
              setOwnerPrice={async (price) => {
                const saved = await change({ owner_prices: { [entry.provider_model_id]: price } });
                if (saved) reload();
                return saved;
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
  setOwnerPrice: (price: OwnerPriceInput | null) => Promise<boolean>;
}

function CatalogRow({ entry, provider, busy, setOwnerPrice }: RowProps) {
  const [open, setOpen] = useState(false);
  const price = headlineText(entry);
  const oldest = oldSince(entry);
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
            {(entry.headline_price?.varies || oldest) && (
              <small>
                {[
                  entry.headline_price?.varies && 'varies',
                  oldest && `read ${ageText(oldest)}`,
                ].filter(Boolean).join(' · ')}
              </small>
            )}
          </span>
          <RemoteBadge provider={provider.display_name} />
        </summary>
        {open && <ModelDetails entry={entry} provider={provider} busy={busy} setOwnerPrice={setOwnerPrice} />}
      </details>
    </li>
  );
}

function ModelDetails({ entry, provider, busy, setOwnerPrice }: RowProps) {
  const { pricing } = entry;
  return (
    <div className="cloud-details" data-testid="cloud-model-details">
      {pricing ? (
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
                      {` read ${ageText(price.old.observed_at)}: ${price.old.reason}`}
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
            <p className="note">Not read: {pricing.unread.join('; ')}</p>
          )}
        </>
      ) : (
        <p className="note" data-testid="cloud-price-reason">
          {entry.pricing_reason ?? 'The provider gives no price.'}
        </p>
      )}
      {entry.expires_at && <p className="note">Offered until {entry.expires_at}</p>}
      {provider.price_source !== 'free' && (
        <OwnerPriceForm entry={entry} busy={busy} setOwnerPrice={setOwnerPrice} />
      )}
    </div>
  );
}

/** The owner's own price: always, or only while the provider's cannot be read. */
function OwnerPriceForm({ entry, busy, setOwnerPrice }: Omit<RowProps, 'provider'>) {
  const saved = entry.owner_price;
  const savedAmount = (unit: 'input_token' | 'output_token') =>
    saved?.prices.find((price) => price.unit === unit)?.amount ?? '';
  const [input, setInput] = useState(savedAmount('input_token'));
  const [output, setOutput] = useState(savedAmount('output_token'));
  const [mode, setMode] = useState<OwnerPriceMode>(saved?.mode ?? 'fallback');
  return (
    <form
      className="enrol-row"
      aria-label={`Your price for ${entry.name ?? entry.provider_model_id}`}
      onSubmit={(event) => {
        event.preventDefault();
        const prices = [
          { unit: 'input_token' as const, amount: input.trim() },
          { unit: 'output_token' as const, amount: output.trim() },
        ].filter((price) => price.amount);
        void setOwnerPrice({ mode, prices });
      }}
    >
      <label className="cloud-own">
        <span className="lbl">Your input price</span>
        <input className="input" inputMode="decimal" value={input} data-testid="cloud-own-input" onChange={(event) => setInput(event.target.value)} />
      </label>
      <label className="cloud-own">
        <span className="lbl">Your output price</span>
        <input className="input" inputMode="decimal" value={output} data-testid="cloud-own-output" onChange={(event) => setOutput(event.target.value)} />
      </label>
      <label className="cloud-own">
        <span className="lbl">Use it</span>
        <select className="input" value={mode} onChange={(event) => setMode(event.target.value as OwnerPriceMode)}>
          <option value="fallback">When there is no current price</option>
          <option value="override">Always</option>
        </select>
      </label>
      <button type="submit" className="btn" data-testid="cloud-own-save" disabled={busy || !(input.trim() || output.trim())}>
        Save
      </button>
      {saved && (
        <button type="button" className="btn quiet" data-testid="cloud-own-remove" disabled={busy} onClick={() => void setOwnerPrice(null)}>
          Remove
        </button>
      )}
    </form>
  );
}
