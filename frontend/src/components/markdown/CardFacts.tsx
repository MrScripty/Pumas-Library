/**
 * A model card's front matter as facts. The backend parses it; this shows the
 * fields people look for by name and keeps the rest one click away.
 */
import type { ReactNode } from 'react';
import { ExternalLink } from '../ui/ExternalLink';

type FrontMatter = Readonly<Record<string, unknown>>;

/** Shown by name, in this order. `repos` names Hugging Face repositories. */
const FACTS: readonly { key: string; label: string; repos?: 'models' | 'datasets' }[] = [
  { key: 'license', label: 'License' },
  { key: 'license_name', label: 'License name' },
  { key: 'license_link', label: 'License link' },
  { key: 'base_model', label: 'Base model', repos: 'models' },
  { key: 'base_model_relation', label: 'Relation to base' },
  { key: 'pipeline_tag', label: 'Task' },
  { key: 'library_name', label: 'Library' },
  { key: 'language', label: 'Language' },
  { key: 'datasets', label: 'Datasets', repos: 'datasets' },
  { key: 'tags', label: 'Tags' },
];

const REPOSITORY_ID = /^[\w.-]+\/[\w.-]+$/;

/** The plain values of a field, or null when it holds something nested. */
function plainValues(value: unknown): string[] | null {
  const items: unknown[] = Array.isArray(value) ? value : [value];
  const texts: string[] = [];
  for (const item of items) {
    if (item === null || item === undefined || item === '') continue;
    if (typeof item === 'object') return null;
    texts.push(String(item));
  }
  return texts;
}

function FactValue({ values, repos }: { values: string[]; repos?: 'models' | 'datasets' | undefined }) {
  const parts: ReactNode[] = values.map((value, index) => {
    const address = repos && REPOSITORY_ID.test(value)
      ? `https://huggingface.co/${repos === 'datasets' ? 'datasets/' : ''}${value}`
      : value;
    const separator = index < values.length - 1 ? ', ' : '';
    return (
      <span key={`${index}-${value}`}>
        {address.startsWith('http')
          ? <ExternalLink href={address} className="text-[hsl(var(--accent-link))] hover:underline">{value}</ExternalLink>
          : value}
        {separator}
      </span>
    );
  });
  return <>{parts}</>;
}

export function CardFacts({ frontMatter, error }: {
  frontMatter: FrontMatter | null | undefined;
  error: string | null | undefined;
}) {
  if (error) {
    return <p role="status" className="text-xs text-[hsl(var(--text-muted))]">{error}</p>;
  }
  if (!frontMatter) return null;
  const facts = FACTS.flatMap((fact) => {
    const values = plainValues(frontMatter[fact.key]);
    return values && values.length > 0 ? [{ ...fact, values }] : [];
  });
  const shown = new Set(facts.map((fact) => fact.key));
  const rest = Object.entries(frontMatter)
    .filter(([key, value]) => !shown.has(key) && value !== null && value !== '');
  return (
    <div className="space-y-2 rounded-md border border-[hsl(var(--border-default))] p-3 text-xs">
      {facts.length > 0 && (
        <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-1">
          {facts.map((fact) => (
            <div key={fact.key} className="contents">
              <dt className="text-[hsl(var(--text-muted))]">{fact.label}</dt>
              <dd className="break-words text-[hsl(var(--text-primary))]">
                <FactValue values={fact.values} repos={fact.repos} />
              </dd>
            </div>
          ))}
        </dl>
      )}
      {rest.length > 0 && (
        <details>
          <summary className="cursor-pointer text-[hsl(var(--text-secondary))]">
            {rest.length} more {rest.length === 1 ? 'field' : 'fields'} from the card
          </summary>
          <dl className="mt-2 space-y-1">
            {rest.map(([key, value]) => {
              const values = plainValues(value);
              return (
                <div key={key}>
                  <dt className="font-mono text-[hsl(var(--text-muted))]">{key}</dt>
                  <dd className="text-[hsl(var(--text-secondary))]">
                    {values
                      ? <span className="break-words">{values.join(', ')}</span>
                      : <pre className="max-h-64 overflow-auto font-mono">{JSON.stringify(value, null, 2)}</pre>}
                  </dd>
                </div>
              );
            })}
          </dl>
        </details>
      )}
    </div>
  );
}
