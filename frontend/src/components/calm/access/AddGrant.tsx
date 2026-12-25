import { useState } from 'react';
import type { ModelInfo } from '../../../types/apps';
import type { ModelSelector } from '../../../types/api-access';
import { codeWords } from '../../../utils/codeWords';
import { takeFocus } from '../../../utils/takeFocus';

const ALL_LOCAL = 'all_local';
const MODEL = 'model:';

/** Picks one model, or all local ones, and what it may be used for. */
export function AddGrant({ name, operations, libraryModels, busy, onAdd, onCancel }: {
  name: string;
  operations: readonly string[];
  libraryModels: readonly ModelInfo[];
  busy: boolean;
  onAdd: (selector: ModelSelector, operations: string[] | null) => Promise<void>;
  onCancel: () => void;
}) {
  const [choice, setChoice] = useState('');
  const [limited, setLimited] = useState(false);
  const [chosen, setChosen] = useState<ReadonlySet<string>>(new Set());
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
        <select ref={takeFocus} className="input" required value={choice} onChange={(event) => setChoice(event.target.value)}>
          <option value="" disabled>Choose</option>
          <option value={ALL_LOCAL}>All local models</option>
          {libraryModels.map((model) => (
            <option key={model.id} value={MODEL + model.id}>{model.name}</option>
          ))}
        </select>
      </label>
      <label>
        <span className="lbl">For</span>
        <select className="input" value={limited ? 'some' : 'all'} onChange={(event) => setLimited(event.target.value === 'some')}>
          <option value="all">Everything it does</option>
          <option value="some">Only some uses</option>
        </select>
      </label>
      {limited && (
        <div className="filters" role="group" aria-label="Uses">
          {operations.map((operation) => (
            <label key={operation} className="chip" data-checked={chosen.has(operation)}>
              <input type="checkbox" checked={chosen.has(operation)} onChange={() => toggle(operation)} />
              {codeWords(operation)}
            </label>
          ))}
        </div>
      )}
      <button type="submit" className="btn primary" disabled={busy || !choice || (limited && chosen.size === 0)}>Allow</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}
