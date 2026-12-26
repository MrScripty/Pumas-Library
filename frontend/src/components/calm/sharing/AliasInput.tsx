import { useState } from 'react';

/**
 * The name the network sees a shared model by. It is saved with the whole list
 * of shared models, so not while a change of that list is under way: the old
 * list would share again what the owner just stopped.
 */
export function AliasInput({ modelId, alias, busy, onSave }: {
  modelId: string;
  alias: string;
  busy: boolean;
  onSave: (alias: string) => void;
}) {
  const [draft, setDraft] = useState(alias);
  return (
    <input
      className="input"
      style={{ width: 160 }}
      aria-label={`Name shared as for ${modelId}`}
      data-testid={`connector-alias-${modelId}`}
      placeholder="Name on the network"
      value={draft}
      disabled={busy}
      onChange={(event) => setDraft(event.target.value)}
      onBlur={() => {
        if (!busy && draft.trim() !== alias) onSave(draft.trim());
      }}
    />
  );
}
