/**
 * Shows the model card, license documents and code the backend stores with a
 * library model, and lets the user fetch the ones it is missing. The backend
 * decides what is stored, what a backfill fetches, and why it skips a model;
 * this panel only renders those results.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { Loader2 } from 'lucide-react';
import { modelsAPI } from '../api/models';
import type { CardMediaReport, CompanionBackfillReport, ModelDocument, ModelDocumentsResponse } from '../types/api';
import { cardMediaSize, formatBytes } from '../utils/formatters';
import { CardFacts } from './markdown/CardFacts';
import { MarkdownDocument } from './markdown/MarkdownDocument';

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** What a check found, or a fetch saved, of the media the card embeds. */
function CardMediaSummary({ media, dryRun }: { media: CardMediaReport; dryRun: boolean }) {
  return (
    <div className="space-y-1">
      {media.message && <div>Images and media: {media.message}</div>}
      {media.files.length > 0 && (
        <div>
          {dryRun ? 'Would save' : 'Saved'} {media.files.length} image or media file(s) from the card,{' '}
          {cardMediaSize(media.total_bytes, media.unknown_size_files)}.
        </div>
      )}
      {media.skipped && media.skipped.length > 0 && (
        <details>
          <summary className="cursor-pointer">{media.skipped.length} file(s) from the card cannot be saved</summary>
          <ul className="list-disc pl-5 break-words">
            {media.skipped.map((skipped) => (
              <li key={skipped.reference}>
                <span className="font-mono">{skipped.url ?? skipped.reference}</span>: {skipped.message}
              </li>
            ))}
          </ul>
        </details>
      )}
    </div>
  );
}

function BackfillSummary({ report }: { report: CompanionBackfillReport }) {
  const model = report.models[0];
  if (!model) return null;
  return (
    <div role="status" className="text-xs text-[hsl(var(--text-secondary))] space-y-1">
      <CompanionSummary report={report} model={model} />
      {model.card_media && <CardMediaSummary media={model.card_media} dryRun={report.dry_run} />}
    </div>
  );
}

function CompanionSummary({ report, model }: {
  report: CompanionBackfillReport;
  model: CompanionBackfillReport['models'][number];
}) {
  if (model.outcome === 'skipped' || model.outcome === 'failed') {
    return (
      <div className="text-[hsl(var(--text-muted))]">
        {model.outcome === 'failed' ? 'Fetch failed' : 'Nothing to fetch'}: {model.message ?? model.reason}
      </div>
    );
  }
  if (model.files.length === 0) {
    return (
      <div className="text-[hsl(var(--text-muted))]">
        Every card, license and code file is already stored.
      </div>
    );
  }
  return (
    <div className="space-y-1">
      <div>
        {report.dry_run ? 'Would fetch' : 'Fetched'} {model.files.length} file(s),{' '}
        {formatBytes(report.total_bytes)}, from revision {model.revision?.slice(0, 12)}:
      </div>
      <ul className="font-mono list-disc pl-5">
        {model.files.map((file) => (
          <li key={file.path}>
            {file.path} ({file.kind}, {formatBytes(file.size_bytes)})
          </li>
        ))}
      </ul>
    </div>
  );
}

/** A Markdown document rendered, or a plain text one as it is written. */
function DocumentText({ document, modelId }: { document: ModelDocument; modelId: string }) {
  if (document.format === 'markdown') {
    return (
      <div className="space-y-3">
        <CardFacts frontMatter={document.front_matter} error={document.front_matter_error} />
        <MarkdownDocument
          markdown={document.body ?? document.content}
          modelId={modelId}
          assets={document.assets}
        />
      </div>
    );
  }
  return (
    <pre className="whitespace-pre-wrap text-xs text-[hsl(var(--text-secondary))]">{document.content}</pre>
  );
}

/** A license file, formatted once it is opened. */
function LicenseDocument({ license, modelId, startOpen }: {
  license: ModelDocument;
  modelId: string;
  startOpen: boolean;
}) {
  const [opened, setOpened] = useState(startOpen);
  return (
    <details
      open={startOpen}
      onToggle={(event) => { if (event.currentTarget.open) setOpened(true); }}
    >
      <summary className="text-xs font-mono cursor-pointer text-[hsl(var(--text-secondary))]">
        {license.path}
      </summary>
      <div className="mt-1 max-h-64 overflow-auto">
        {opened && <DocumentText document={license} modelId={modelId} />}
      </div>
    </details>
  );
}

export function ModelDocumentsPanel({ modelId }: { modelId: string }) {
  const [documents, setDocuments] = useState<ModelDocumentsResponse | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [plan, setPlan] = useState<CompanionBackfillReport | null>(null);
  const [busy, setBusy] = useState(false);

  // Only the newest load may change what is shown.
  const generation = useRef(0);

  const load = useCallback(async () => {
    const current = ++generation.current;
    setLoading(true);
    setError(null);
    try {
      const next = await modelsAPI.getModelDocuments(modelId);
      if (current === generation.current) setDocuments(next);
    } catch (e) {
      if (current === generation.current) setError(errorText(e));
    } finally {
      if (current === generation.current) setLoading(false);
    }
  }, [modelId]);

  useEffect(() => {
    void load();
    return () => {
      generation.current += 1;
    };
  }, [load]);

  const backfill = async (dryRun: boolean) => {
    setBusy(true);
    setError(null);
    try {
      const report = await modelsAPI.backfillModelCompanionFiles(modelId, dryRun);
      setPlan(report);
      if (!dryRun) await load();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  if (loading) {
    return (
      <div className="flex justify-center py-4">
        <Loader2 className="w-5 h-5 animate-spin text-[hsl(var(--text-muted))]" />
      </div>
    );
  }

  const planned = plan?.dry_run
    && (plan.models[0]?.outcome === 'planned' || (plan.card_media_files ?? 0) > 0);

  return (
    <div className="space-y-4">
      {error && (
        <div role="alert" className="text-xs text-[hsl(var(--accent-error))]">
          {error}
        </div>
      )}

      {(documents?.backfill_available || documents?.card_media_missing) && (
        <div className="space-y-2">
          <div className="flex gap-2">
            <button
              type="button"
              disabled={busy}
              onClick={() => void backfill(true)}
              className="px-3 py-1.5 rounded text-sm bg-[hsl(var(--surface-high))] hover:bg-[hsl(var(--surface-mid))]"
            >
              Check for missing card, license, code and card images
            </button>
            {planned && (
              <button
                type="button"
                disabled={busy}
                onClick={() => void backfill(false)}
                className="px-3 py-1.5 rounded text-sm bg-[hsl(var(--launcher-accent-primary)/0.2)]"
              >
                Fetch them
              </button>
            )}
          </div>
          {plan && <BackfillSummary report={plan} />}
        </div>
      )}

      <section className="space-y-2">
        <h3 className="text-sm font-medium text-[hsl(var(--text-primary))]">Model card</h3>
        {documents?.model_card ? (
          <div className="space-y-3">
            <div className="text-xs font-mono text-[hsl(var(--text-muted))]">
              {documents.model_card.path}
            </div>
            <DocumentText document={documents.model_card} modelId={modelId} />
          </div>
        ) : (
          <div className="text-sm text-[hsl(var(--text-muted))]">No model card is stored.</div>
        )}
      </section>

      <section className="space-y-2">
        <h3 className="text-sm font-medium text-[hsl(var(--text-primary))]">License</h3>
        {documents && documents.licenses.length > 0 ? (
          documents.licenses.map((license) => (
            <LicenseDocument
              key={license.path}
              license={license}
              modelId={modelId}
              startOpen={license === documents.licenses[0]}
            />
          ))
        ) : (
          <div className="text-sm text-[hsl(var(--text-muted))]">No license file is stored.</div>
        )}
      </section>

      <section className="space-y-2">
        <h3 className="text-sm font-medium text-[hsl(var(--text-primary))]">Code</h3>
        <p className="text-xs text-[hsl(var(--text-muted))]">
          Stored for inspection only. Pumas never executes model repository code.
          {documents?.requires_custom_code &&
            ' This model’s config names custom code; runtimes that would need it refuse to load the model.'}
        </p>
        {documents && documents.code_files.length > 0 ? (
          <ul className="text-xs font-mono list-disc pl-5 text-[hsl(var(--text-secondary))]">
            {documents.code_files.map((file) => (
              <li key={file.path}>
                {file.path} ({formatBytes(file.size_bytes)})
              </li>
            ))}
          </ul>
        ) : (
          <div className="text-sm text-[hsl(var(--text-muted))]">No code files are stored.</div>
        )}
      </section>
    </div>
  );
}
