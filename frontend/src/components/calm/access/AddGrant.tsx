import { useId, useState } from 'react';
import type { RemoteProviderView } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import type { AccessGrant, ModelSelector } from '../../../types/api-access';
import { useRemoteCatalog } from '../../../hooks/useRemoteProviders';
import { codeWords } from '../../../utils/codeWords';
import { takeFocus } from '../../../utils/takeFocus';

const ALL_LOCAL = 'all_local';
const ALL_CLOUD = 'all_remote';
const MODEL = 'model:';
const PROVIDER = 'provider:';
/** One model of a provider, named in a field of its own. */
const ONE_OF = 'one-of:';

/** The choice that stands for what a grant covers. */
function choiceOf(selector: ModelSelector): string {
  if (selector.kind === 'model') return MODEL + selector.model;
  if (selector.kind === 'provider') return PROVIDER + selector.provider;
  return selector.kind === 'all_local' ? ALL_LOCAL : ALL_CLOUD;
}

function selectorOf(choice: string): ModelSelector {
  if (choice === ALL_LOCAL) return { kind: 'all_local' };
  if (choice === ALL_CLOUD) return { kind: 'all_remote' };
  return choice.startsWith(PROVIDER)
    ? { kind: 'provider', provider: choice.slice(PROVIDER.length) }
    : { kind: 'model', model: choice.slice(MODEL.length) };
}

/**
 * Picks one model, all local or all cloud ones, or all of a cloud provider, and
 * what it may be used for. The backend keeps one grant for each, so choosing what is
 * granted already changes that grant, and starts from its uses.
 */
export function AddGrant({ name, operations, grants, libraryModels, cloud, onlyCloud, busy, budgetOpen, onPickCloud, onAdd, onCancel }: {
  name: string;
  operations: readonly string[];
  /** What `name` is granted already. */
  grants: readonly AccessGrant[];
  libraryModels: readonly ModelInfo[];
  /** The cloud providers that are on. */
  cloud: readonly RemoteProviderView[];
  /** For the owner, who may use every local model. */
  onlyCloud: boolean;
  busy: boolean;
  /** A budget beside this form is not saved yet. */
  budgetOpen: boolean;
  /** Whether the model picked is a cloud one, each time one is picked. */
  onPickCloud: (isCloud: boolean) => void;
  onAdd: (selector: ModelSelector, operations: string[] | null) => Promise<void>;
  onCancel: () => void;
}) {
  const [wanted, setPicked] = useState('');
  const [model, setModel] = useState('');
  // A provider can be turned off while the form is open.
  const provider = [PROVIDER, ONE_OF].find((kind) => wanted.startsWith(kind));
  const gone = wanted === ALL_CLOUD ? cloud.length === 0 : provider && !cloud.some(({ id }) => wanted === provider + id);
  const picked = gone ? '' : wanted;
  const oneOf = cloud.find(({ id }) => picked === ONE_OF + id);
  const choice = !oneOf ? picked : model.trim() && `${MODEL}${oneOf.id}:${model.trim()}`;
  const isCloud = picked === ALL_CLOUD || picked.startsWith(PROVIDER) || oneOf !== undefined;
  const biller = oneOf ?? cloud.find(({ id }) => picked === PROVIDER + id);
  const paid = (biller ? [biller] : cloud).filter(({ price_source: source }) => source !== 'free');
  const [limited, setLimited] = useState(false);
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
  const grantFor = (value: string) => grants.find((grant) => choiceOf(grant.selector) === value);
  const choose = (value: string) => {
    const present = grantFor(value)?.operations;
    setLimited(Boolean(present));
    setChosen(new Set(present));
  };
  // A grant made elsewhere can name a use by another of its names.
  const uses = [...new Set([...operations, ...(grantFor(choice)?.operations ?? [])])];
  const toggle = (operation: string) =>
    setChosen((current) => {
      const next = new Set(current);
      if (!next.delete(operation)) next.add(operation);
      return next;
    });

  return (
    <form
      className="access-form"
      aria-label={`Let ${name} use a model`}
      onSubmit={(event) => {
        event.preventDefault();
        void onAdd(selectorOf(choice), limited ? [...chosen] : null);
      }}
    >
      <label>
        <span className="lbl">Model</span>
        <select ref={takeFocus} className="input" required value={picked} onChange={(event) => {
          const value = event.target.value;
          setPicked(value);
          setModel('');
          choose(value);
          onPickCloud([ALL_CLOUD, PROVIDER, ONE_OF].some((kind) => value.startsWith(kind)));
        }}>
          <option value="" disabled>Choose</option>
          {!onlyCloud && <option value={ALL_LOCAL}>All local models</option>}
          {cloud.length > 0 && <option value={ALL_CLOUD}>All cloud models</option>}
          {cloud.map(({ id, display_name: provider }) => (
            <optgroup key={id} label={provider}>
              <option value={PROVIDER + id}>All {provider} models</option>
              <option value={ONE_OF + id}>One {provider} model…</option>
            </optgroup>
          ))}
          {!onlyCloud && libraryModels.length > 0 && (
            <optgroup label="Library">
              {libraryModels.map((known) => (
                <option key={known.id} value={MODEL + known.id}>{known.name}</option>
              ))}
            </optgroup>
          )}
        </select>
      </label>
      {oneOf && (
        <CloudModel
          provider={oneOf}
          value={model}
          onChange={(value) => {
            setModel(value);
            // Correcting a name keeps the uses that were chosen for it.
            const named = `${MODEL}${oneOf.id}:${value.trim()}`;
            if (grantFor(named) || grantFor(choice)) choose(named);
          }}
        />
      )}
      <label>
        <span className="lbl">For</span>
        <select className="input" disabled={!choice} value={limited ? 'some' : 'all'} onChange={(event) => setLimited(event.target.value === 'some')}>
          <option value="all">Everything it does</option>
          <option value="some">Only some uses</option>
        </select>
      </label>
      {limited && (
        <div className="filters" role="group" aria-label="Uses">
          {uses.map((operation) => (
            <label key={operation} className="chip" data-checked={chosen.has(operation)}>
              <input type="checkbox" checked={chosen.has(operation)} onChange={() => toggle(operation)} />
              {codeWords(operation)}
            </label>
          ))}
        </div>
      )}
      {isCloud && paid.length > 0 && (
        <p className="warn-text" role="status" data-testid="access-costs">
          Cloud models cost money: {biller ? biller.display_name : 'each provider'} bills your account for what {onlyCloud ? 'you use' : `${name} uses`}.
        </p>
      )}
      {isCloud && budgetOpen && <p className="note" role="status">Save or cancel the budget first.</p>}
      <button type="submit" className="btn primary" disabled={busy || (isCloud && budgetOpen) || !choice || (limited && chosen.size === 0)}>{grantFor(choice) ? 'Change' : 'Allow'}</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}

/** Names one model of a provider, with those it lists as suggestions. */
function CloudModel({ provider, value, onChange }: {
  provider: RemoteProviderView;
  value: string;
  onChange: (value: string) => void;
}) {
  const { catalog, error } = useRemoteCatalog(provider.id, provider.catalog_observed_at ?? '');
  const id = useId();
  return (
    <label>
      <span className="lbl">{provider.display_name} model</span>
      <input ref={takeFocus} className="input" required list={id} spellCheck={false} value={value} onChange={(event) => onChange(event.target.value)} />
      <datalist id={id}>
        {catalog?.models.map((model) => (
          <option key={model.id} value={model.provider_model_id}>{model.name}</option>
        ))}
      </datalist>
      {error && <span className="warn-text" role="status">{error}</span>}
    </label>
  );
}
