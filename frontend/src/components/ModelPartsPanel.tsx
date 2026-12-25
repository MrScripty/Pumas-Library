/**
 * Connects the library files a model is loaded from: which parts its engine
 * needs, what is connected, and which files could fill each one. The backend
 * decides all of it (`get_model_parts`); this panel shows its answers and
 * saves the person's choice.
 */

import { useCallback, useEffect, useId, useState } from 'react';
import { Check, CircleHelp, LoaderCircle, TriangleAlert } from 'lucide-react';
import { modelsAPI } from '../api/models';
import type {
  ModelComponents,
  ModelPart,
  PartFile,
  PartFit,
  RuntimeParts,
} from '../types/api-runtime-profiles';
import { formatBytes } from '../utils/formatters';
import { useModelParts } from './useModelParts';

/** The groups a part's files are offered in, best first. */
const FIT_GROUPS: readonly { fit: PartFit; label: string }[] = [
  { fit: 'confirmed', label: 'Fits' },
  { fit: 'likely', label: 'Likely fits' },
  { fit: 'unconfirmed', label: 'May fit, unconfirmed' },
  { fit: 'unrecognized', label: 'Not recognized, unconfirmed' },
  { fit: 'mismatch', label: 'Another kind of file' },
  { fit: 'unavailable', label: 'Not available now' },
];

const NEED_LABELS: Record<ModelPart['need'], string> = {
  required: 'Needed',
  one_of: 'Needed, one of these',
  optional: 'Optional',
  not_used: 'Not used',
};

/** A file's identity in the answer: its package and its path there. */
function fileKey(file: { model_id?: string | null; file: string }): string {
  return `${file.model_id ?? ''}\n${file.file}`;
}

function fileLabel(file: PartFile): string {
  const name = file.file.split('/').pop() ?? file.file;
  const where = file.model_id == null ? 'this model' : file.model_name;
  return `${name}, ${where}${file.bytes > 0 ? ` (${formatBytes(file.bytes)})` : ''}`;
}

/**
 * The choice a part starts with: its working connection, else the only
 * confirmed file, else the connection that no longer works. That one stays
 * chosen, so saving another part never drops it without a word.
 */
function startingChoice(part: ModelPart, files: readonly PartFile[]): string {
  if (part.connected?.valid) return fileKey(part.connected);
  const proposed = part.proposed == null ? undefined : files[part.proposed];
  if (proposed) return fileKey(proposed);
  return part.connected ? fileKey(part.connected) : '';
}

/** How many files are worth looking at, for a part nothing is chosen for. */
function openHint(part: ModelPart): string | null {
  const count = (...fits: PartFit[]) =>
    part.candidates.filter((candidate) => fits.includes(candidate.fit)).length;
  const files = (total: number) => (total === 1 ? '1 file' : `${total} files`);
  const fitting = count('confirmed', 'likely');
  if (fitting > 0) return `${files(fitting)} in the library ${fitting === 1 ? 'fits or likely fits' : 'fit or likely fit'}. Choose one.`;
  const open = count('unconfirmed', 'unrecognized');
  return open > 0 ? `${files(open)} may fit, but Pumas cannot confirm it.` : null;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

interface PartFieldProps {
  part: ModelPart;
  files: readonly PartFile[];
  choice: string;
  /** Another part that can stand in for this one is chosen. */
  covered: boolean;
  disabled: boolean;
  onChoose: (key: string) => void;
}

function PartField({ part, files, choice, covered, disabled, onChoose }: PartFieldProps) {
  const id = useId();
  const chosen = part.candidates.find((candidate) => {
    const file = files[candidate.file];
    return file && fileKey(file) === choice;
  });
  const connectedKey = part.connected ? fileKey(part.connected) : null;
  const broken = part.connected && !part.connected.valid ? part.connected : null;
  const listed = choice === '' || chosen !== undefined;
  const proposed =
    chosen !== undefined && chosen.file === part.proposed && connectedKey !== choice;
  const needed = part.need === 'required' || (part.need === 'one_of' && !covered);
  const missing = needed || part.need === 'optional' ? part.missing : null;
  const unfilled = choice === '' || (broken !== null && choice === connectedKey);
  const detail =
    chosen?.reason ??
    (unfilled ? (missing ?? part.note ?? (needed ? openHint(part) : null)) : null);
  return (
    <div className="part">
      <label className="part-name" htmlFor={id}>
        {part.label}
        <small>{covered && choice === '' ? 'Not needed with this choice' : NEED_LABELS[part.need]}</small>
      </label>
      <select
        id={id}
        className="input"
        value={choice}
        disabled={disabled}
        aria-describedby={`${id}-detail`}
        onChange={(event) => onChoose(event.target.value)}
      >
        <option value="">Not connected</option>
        {!listed && <option value={choice}>{choice.split('\n').pop()}</option>}
        {FIT_GROUPS.map(({ fit, label }) => {
          const offered = part.candidates.filter((candidate) => candidate.fit === fit);
          if (offered.length === 0) return null;
          return (
            <optgroup key={fit} label={label}>
              {offered.map((candidate) => {
                const file = files[candidate.file];
                return file ? (
                  <option key={candidate.file} value={fileKey(file)} disabled={fit === 'unavailable'}>
                    {fileLabel(file)}
                  </option>
                ) : null;
              })}
            </optgroup>
          );
        })}
      </select>
      <div id={`${id}-detail`} className="part-detail">
        {broken && (
          <p className="warn">
            <TriangleAlert className="i xs" aria-hidden="true" />
            <span>
              The connected file no longer works: {broken.reason}
            </span>
          </p>
        )}
        {detail && (
          <p className={unfilled && part.need === 'required' && missing ? 'warn' : undefined}>
            {chosen?.fit === 'confirmed' ? (
              <Check className="i xs ok" aria-hidden="true" />
            ) : (
              chosen && <CircleHelp className="i xs" aria-hidden="true" />
            )}
            <span>
              {proposed && 'Suggested. '}
              {detail}
            </span>
          </p>
        )}
      </div>
    </div>
  );
}

interface RuntimePartsFormProps {
  modelId: string;
  runtime: RuntimeParts;
  files: readonly PartFile[];
  busy: boolean;
  onRecipe: (recipe: string) => void;
  /** Resolves to whether the new answer is shown. */
  onSaved: (notice: string) => Promise<boolean>;
}

function RuntimePartsForm({ modelId, runtime, files, busy, onRecipe, onSaved }: RuntimePartsFormProps) {
  const recipeId = useId();
  const parts = runtime.parts.filter((part) => part.need !== 'not_used');
  const unused = runtime.parts.filter((part) => part.need === 'not_used');
  // What the person picked here; every other part keeps its starting choice.
  const [picked, setPicked] = useState<Record<string, string>>({});
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const choiceOf = (part: ModelPart) => picked[part.slot] ?? startingChoice(part, files);
  // A connection that no longer works stays chosen but fills nothing.
  const fills = (part: ModelPart) => {
    const choice = choiceOf(part);
    const broken = part.connected && !part.connected.valid ? fileKey(part.connected) : null;
    return choice !== '' && choice !== broken;
  };
  const recipe = runtime.recipes.find((option) => option.id === runtime.recipe);
  const named = runtime.recipes.filter((option) => option.confirmed);
  const others = runtime.recipes.filter((option) => !option.confirmed);

  const slots = parts.flatMap((part) => {
    const [owner, file] = choiceOf(part).split('\n');
    return file ? [{ slot: part.slot, file, ...(owner ? { model_id: owner } : {}) }] : [];
  });
  const slotKeys = (list: ModelComponents['slots']) =>
    list.map((slot) => `${slot.slot}\n${fileKey(slot)}`).sort().join('\n\n');
  const changed =
    runtime.connected == null ||
    slotKeys(runtime.connected.slots) !== slotKeys(slots) ||
    (runtime.connected.recipe ?? null) !== (runtime.recipe ?? null);

  const run = async (action: () => Promise<unknown>, notice: string, picksAreSaved: boolean) => {
    setSaving(true);
    setError(null);
    try {
      await action();
      if (!picksAreSaved) setPicked({});
      // Until the new answer is shown, saved picks say what is connected.
      if (await onSaved(notice)) setPicked({});
    } catch (reason) {
      setError(errorText(reason));
    } finally {
      setSaving(false);
    }
  };
  const save = () =>
    run(
      () =>
        modelsAPI.setModelComponents(modelId, {
          runtime: runtime.runtime,
          ...(runtime.recipe ? { recipe: runtime.recipe } : {}),
          slots,
        }),
      'Parts connected.',
      true
    );
  const clear = () => run(() => modelsAPI.clearModelComponents(modelId), 'Parts disconnected.', false);

  const option = (entry: RuntimeParts['recipes'][number]) => (
    <option key={entry.id} value={entry.id}>
      {entry.name}
    </option>
  );

  return (
    <form
      className="parts-form"
      aria-label={`Parts for ${runtime.label}`}
      onSubmit={(event) => {
        event.preventDefault();
        void save();
      }}
    >
      <h3>{runtime.label}</h3>
      <p className={`parts-state ${runtime.state}`} role="status">
        {runtime.state === 'ready' ? (
          <Check className="i sm" aria-hidden="true" />
        ) : runtime.state === 'optional' ? (
          <CircleHelp className="i sm" aria-hidden="true" />
        ) : (
          <TriangleAlert className="i sm" aria-hidden="true" />
        )}
        <span>{runtime.reason}</span>
      </p>
      {runtime.recipes.length > 0 && (
        <div className="part">
          <label className="part-name" htmlFor={recipeId}>
            Recipe
            <small>How {runtime.label} runs this model</small>
          </label>
          <select
            id={recipeId}
            className="input"
            value={recipe ? recipe.id : ''}
            disabled={busy || saving}
            aria-describedby={`${recipeId}-detail`}
            onChange={(event) => onRecipe(event.target.value)}
          >
            {!recipe && (
              <option value="" disabled>
                Choose a recipe
              </option>
            )}
            {named.length > 0 && <optgroup label="Named by this model’s files">{named.map(option)}</optgroup>}
            {others.length > 0 && <optgroup label="Others, unconfirmed">{others.map(option)}</optgroup>}
          </select>
          <div id={`${recipeId}-detail`} className="part-detail">
            {recipe && (
              <p>
                <span>{[recipe.reason, recipe.description].filter(Boolean).join(' ')}</span>
              </p>
            )}
          </div>
        </div>
      )}
      {parts.map((part) => (
        <PartField
          key={part.slot}
          part={part}
          files={files}
          choice={choiceOf(part)}
          covered={parts.some((other) => part.alternatives.includes(other.slot) && fills(other))}
          disabled={saving}
          onChoose={(key) => setPicked((current) => ({ ...current, [part.slot]: key }))}
        />
      ))}
      {unused.map((part) => (
        <p key={part.slot} className="part-detail warn">
          {part.label}: {part.connected?.file}. {part.connected?.reason} Saving removes it.
        </p>
      ))}
      {runtime.replaces && slots.length > 0 && (
        <p className="note">Connecting these replaces the parts saved for {runtime.replaces}.</p>
      )}
      {error && (
        <p className="message error" role="alert">
          <TriangleAlert className="i sm" aria-hidden="true" />
          {error}
        </p>
      )}
      <div className="parts-actions">
        <button
          type="submit"
          className="btn primary"
          disabled={busy || saving || slots.length === 0 || !changed}
        >
          {saving ? 'Saving' : 'Connect parts'}
        </button>
        {runtime.connected && (
          <button type="button" className="btn quiet" disabled={busy || saving} onClick={() => void clear()}>
            Disconnect all
          </button>
        )}
      </div>
    </form>
  );
}

interface ModelPartsPanelProps {
  modelId: string;
  /** Show only this engine's parts. */
  provider?: string | null;
  /** The preset the model is to run with. */
  profileId?: string | null | undefined;
  /** Called after the connections changed. */
  onChanged?: () => void;
}

export function ModelPartsPanel({ modelId, provider, profileId, onChanged }: ModelPartsPanelProps) {
  const { read, ...answer } = useModelParts(modelId, { profileId });
  const [notice, setNotice] = useState<string | null>(null);
  useEffect(() => setNotice(null), [modelId]);
  const saved = useCallback(
    async (text: string) => {
      setNotice(text);
      onChanged?.();
      return read();
    },
    [onChanged, read]
  );
  const parts = answer.parts;
  const runtimes = (parts?.runtimes ?? []).filter((entry) => !provider || entry.provider === provider);
  return (
    <section className="calm parts" aria-label="Parts" aria-busy={answer.status === 'loading'}>
      <p className="note">Some models are loaded from several files. Choose which library file is each part.</p>
      {answer.status === 'loading' && !parts && (
        <p className="note" role="status">
          <LoaderCircle className="i sm animate-spin" aria-hidden="true" /> Reading the library’s files.
        </p>
      )}
      {answer.status === 'unavailable' && (
        <p className="message error" role="alert">
          <TriangleAlert className="i sm" aria-hidden="true" />
          The parts could not be read: {answer.message}
        </p>
      )}
      {parts?.reason && <p className="note">{parts.reason}</p>}
      {runtimes.map((runtime) => (
        <RuntimePartsForm
          key={runtime.runtime}
          modelId={modelId}
          runtime={runtime}
          files={parts?.files ?? []}
          busy={answer.status === 'loading'}
          onRecipe={(recipe) => {
            setNotice(null);
            void read(recipe);
          }}
          onSaved={saved}
        />
      ))}
      <p className="note" role="status">
        {notice}
      </p>
    </section>
  );
}
