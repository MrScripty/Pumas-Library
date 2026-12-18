import type { RuntimeProviderInfo } from '../../../types/api-runtime-profiles';
import { presetOptions } from './RuntimeProfileSettingsDraft';
import type { RuntimeProfileDraft, RuntimeProfileDraftUpdater } from './RuntimeProfileSettingsShared';

type PresetOptionsFieldsProps = {
  draft: RuntimeProfileDraft;
  onUpdateDraft: RuntimeProfileDraftUpdater;
  providerInfo: RuntimeProviderInfo;
};

const fieldClass =
  'w-full px-2 py-1.5 rounded bg-[hsl(var(--launcher-bg-secondary))] border border-[hsl(var(--launcher-border)/0.3)] text-[hsl(var(--launcher-text-primary))]';

/**
 * The launch options the runtime's plugin declares for its presets, rendered
 * from the backend's declaration: a checkbox for a flag, a list for a choice.
 */
export function PresetOptionsFields({ draft, onUpdateDraft, providerInfo }: PresetOptionsFieldsProps) {
  const options = presetOptions(draft, providerInfo);
  const setValue = (id: string, value: boolean | string) =>
    onUpdateDraft('options', { ...draft.options, [id]: value });

  return (
    <>
      {options.map((option) => {
        const kind = option.kind;
        if (kind.type === 'flag') {
          return (
            <label
              key={option.id}
              className="flex items-start gap-2 text-xs text-[hsl(var(--launcher-text-muted))]"
            >
              <input
                type="checkbox"
                checked={draft.options[option.id] === true}
                onChange={(event) => setValue(option.id, event.target.checked)}
              />
              <span>
                <span className="block text-[hsl(var(--launcher-text-primary))]">{option.label}</span>
                <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">
                  {option.description}
                </span>
              </span>
            </label>
          );
        }
        const current = draft.options[option.id];
        return (
          <label key={option.id} className="space-y-1 text-xs text-[hsl(var(--launcher-text-muted))]">
            <span>{option.label}</span>
            <select
              value={typeof current === 'string' ? current : kind.default}
              onChange={(event) => setValue(option.id, event.target.value)}
              className={fieldClass}
            >
              {kind.choices.map((choice) => (
                <option key={choice.id} value={choice.id}>
                  {choice.label}
                </option>
              ))}
            </select>
            <span className="block text-[hsl(var(--launcher-text-muted)/0.75)]">{option.description}</span>
          </label>
        );
      })}
    </>
  );
}
