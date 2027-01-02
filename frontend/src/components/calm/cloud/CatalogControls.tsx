import { MODALITY_TEXT, SORT_TEXT, type CatalogChoice, type CatalogOffer, type CatalogSort } from './catalogView';
import type { RemoteModality } from '@pumas/desktop-contract';

interface ControlsProps {
  choice: CatalogChoice;
  offer: CatalogOffer;
  /** How many models match, of how many, and how many say too little to tell. */
  count: { matches: number; all: number; unstated: number };
  onChange: (change: Partial<CatalogChoice>) => void;
}

/** What to show of a provider's models, and in what order. */
export function CatalogControls({ choice, offer, count, onChange }: ControlsProps) {
  const filtered = choice.free || Boolean(choice.takes || choice.makes || choice.query.trim());
  return (
    <>
      <div className="cloud-choices" role="group" aria-label="Filter and sort models">
        {offer.free && (
          <button
            type="button"
            className="chip"
            aria-pressed={choice.free}
            data-testid="cloud-free"
            onClick={() => onChange({ free: !choice.free })}
          >
            Free
          </button>
        )}
        <ModalityChoice label="Takes" options={offer.takes} value={choice.takes} onChange={(takes) => onChange({ takes })} />
        <ModalityChoice label="Makes" options={offer.makes} value={choice.makes} onChange={(makes) => onChange({ makes })} />
        {offer.sorts.length > 1 && (
          <label className="cloud-choice end">
            <span className="lbl">Sort by</span>
            <select
              className="input"
              value={choice.sort}
              data-testid="cloud-sort"
              onChange={(event) => onChange({ sort: event.target.value as CatalogSort })}
            >
              {offer.sorts.map((sort) => <option key={sort} value={sort}>{SORT_TEXT[sort]}</option>)}
            </select>
          </label>
        )}
      </div>
      <p className="note cloud-count" role="status" data-testid="cloud-count">
        {filtered && `${count.matches.toLocaleString('en-US')} of `}
        {count.all.toLocaleString('en-US')} {count.all === 1 ? 'model' : 'models'}
        {count.unstated > 0 && `. ${count.unstated.toLocaleString('en-US')} more may fit, but the provider does not say what they take or make`}
      </p>
    </>
  );
}

function ModalityChoice({ label, options, value, onChange }: {
  label: string;
  options: readonly RemoteModality[];
  value: RemoteModality | '';
  onChange: (value: RemoteModality | '') => void;
}) {
  if (options.length === 0) return null;
  return (
    <label className="cloud-choice">
      <span className="lbl">{label}</span>
      <select
        className="input"
        value={value}
        data-testid={`cloud-${label.toLowerCase()}`}
        onChange={(event) => onChange(event.target.value as RemoteModality | '')}
      >
        <option value="">Anything</option>
        {options.map((modality) => <option key={modality} value={modality}>{MODALITY_TEXT[modality]}</option>)}
      </select>
    </label>
  );
}
