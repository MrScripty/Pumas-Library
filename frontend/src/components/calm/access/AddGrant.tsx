import { useState } from 'react';
import type { ModelInfo } from '../../../types/apps';
import type { AccessGrant, ModelSelector } from '../../../types/api-access';
import { codeWords } from '../../../utils/codeWords';
import { takeFocus } from '../../../utils/takeFocus';

const ALL_LOCAL = 'all_local';
const MODEL = 'model:';

/** The choice that stands for what a grant covers; `null` for one that is not offered here. */
function choiceOf(selector: ModelSelector): string | null {
  if (selector.kind === 'model') return MODEL + selector.model;
  return selector.kind === 'all_local' ? ALL_LOCAL : null;
}

/**
 * Picks one model, or all local ones, and what it may be used for. The backend
 * keeps one grant for each, so choosing what is granted already changes that
 * grant, and starts from its uses.
 */
export function AddGrant({ name, operations, grants, libraryModels, busy, onAdd, onCancel }: {
  name: string;
  operations: readonly string[];
  /** What `name` is granted already. */
  grants: readonly AccessGrant[];
  libraryModels: readonly ModelInfo[];
  busy: boolean;
  onAdd: (selector: ModelSelector, operations: string[] | null) => Promise<void>;
  onCancel: () => void;
}) {
  const [choice, setChoice] = useState('');
  const [limited, setLimited] = useState(false);
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
  const grantFor = (value: string) => grants.find((grant) => choiceOf(grant.selector) === value);
  const choose = (value: string) => {
    const present = grantFor(value)?.operations;
    setChoice(value);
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
        const selector: ModelSelector =
          choice === ALL_LOCAL ? { kind: 'all_local' } : { kind: 'model', model: choice.slice(MODEL.length) };
        void onAdd(selector, limited ? [...chosen] : null);
      }}
    >
      <label>
        <span className="lbl">Model</span>
        <select ref={takeFocus} className="input" required value={choice} onChange={(event) => choose(event.target.value)}>
          <option value="" disabled>Choose</option>
          <option value={ALL_LOCAL}>All local models</option>
          {libraryModels.map((model) => (
            <option key={model.id} value={MODEL + model.id}>{model.name}</option>
          ))}
        </select>
      </label>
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
      <button type="submit" className="btn primary" disabled={busy || !choice || (limited && chosen.size === 0)}>{grantFor(choice) ? 'Change' : 'Allow'}</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}
