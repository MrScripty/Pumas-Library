import { useState } from 'react';

/** The name the network sees a shared model by. */
export function AliasInput({ modelId, alias, onSave }: { modelId: string; alias: string; onSave: (alias: string) => void }) {
  const [draft, setDraft] = useState(alias);
  return (
    <input
      className="input"
      style={{ width: 160 }}
      aria-label={`Name shared as for ${modelId}`}
      data-testid={`connector-alias-${modelId}`}
      placeholder="Name on the network"
      value={draft}
      onChange={(event) => setDraft(event.target.value)}
      onBlur={() => {
        if (draft.trim() !== alias) onSave(draft.trim());
      }}
    />
  );
}
