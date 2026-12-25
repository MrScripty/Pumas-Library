/**
 * How much of the media its card shows Pumas saves with each model. The
 * backend owns the limits and applies them; this shows and changes them.
 */

import { useCallback, useEffect, useRef, useState, type SubmitEvent } from 'react';
import { api } from '../api/adapter';
import type { CardMediaSettingsOutcome } from '../types/api';

type Settings = NonNullable<CardMediaSettingsOutcome['settings']>;

const BYTES_PER_MB = 1_000_000;

export function CardMediaSettings() {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [megabytes, setMegabytes] = useState('');
  const [files, setFiles] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  // Only the newest call may change what is shown.
  const generation = useRef(0);

  const run = useCallback(async (call: () => Promise<CardMediaSettingsOutcome>, saving: boolean) => {
    const current = ++generation.current;
    setBusy(true);
    setError(null);
    setSaved(false);
    try {
      const outcome = await call();
      if (current !== generation.current) return;
      if (outcome.success && outcome.settings) {
        setSettings(outcome.settings);
        // Exact, so saving an untouched field keeps the limit to the byte.
        setMegabytes(String(outcome.settings.max_bytes / BYTES_PER_MB));
        setFiles(String(outcome.settings.max_files));
        setSaved(saving);
      } else {
        setError(outcome.error ?? 'The card media setting could not be read.');
      }
    } catch (cause) {
      if (current === generation.current) {
        setError(cause instanceof Error ? cause.message : 'The card media setting could not be read.');
      }
    } finally {
      if (current === generation.current) setBusy(false);
    }
  }, []);

  useEffect(() => {
    void run(() => api.get_card_media_settings(), false);
    return () => {
      generation.current += 1;
    };
  }, [run]);

  const maxBytes = Math.round(Number(megabytes) * BYTES_PER_MB);
  const maxFiles = Number(files);
  const valid = megabytes.trim() !== '' && Number.isSafeInteger(maxBytes) && maxBytes >= 0
    && files.trim() !== '' && Number.isInteger(maxFiles) && maxFiles >= 0 && maxFiles <= 0xffff_ffff;
  const save = (event: SubmitEvent) => {
    event.preventDefault();
    if (valid) void run(() => api.set_card_media_settings(maxBytes, maxFiles), true);
  };
  const isDefault = settings !== null
    && settings.max_bytes === settings.default_max_bytes && settings.max_files === settings.default_max_files;

  return (
    <section aria-label="Card media setting" className="space-y-2 border-t border-[hsl(var(--launcher-border)/0.5)] pt-3">
      <p className="text-xs text-[hsl(var(--launcher-text-tertiary))]">
        The most images, video and audio to save from one model&apos;s card. Applies to new downloads and
        imports, and to the fetch above. 0 MB saves none; what is already saved stays.
      </p>
      {error && <p className="message error" role="alert">{error}</p>}
      {/* Saving new limits also repairs a setting that cannot be read. */}
      {(settings !== null || error !== null) && (
        <form className="flex items-center gap-3 flex-wrap" onSubmit={save}>
          <label className="flex items-center gap-2">
            <span>Size per model (MB)</span>
            <input
              type="number"
              min="0"
              step="any"
              value={megabytes}
              disabled={busy}
              onChange={(event) => setMegabytes(event.target.value)}
            />
          </label>
          <label className="flex items-center gap-2">
            <span>Files per model</span>
            <input
              type="number"
              min="0"
              step="1"
              value={files}
              disabled={busy}
              onChange={(event) => setFiles(event.target.value)}
            />
          </label>
          <button type="submit" className="btn" disabled={busy || !valid}>Save</button>
          {settings && <button
            type="button"
            className="btn quiet"
            disabled={busy || isDefault}
            onClick={() => void run(
              () => api.set_card_media_settings(settings.default_max_bytes, settings.default_max_files),
              true,
            )}
          >
            Use default ({settings.default_max_bytes / BYTES_PER_MB} MB, {settings.default_max_files} files)
          </button>}
          {saved && <span role="status" className="note">Saved.</span>}
        </form>
      )}
    </section>
  );
}
