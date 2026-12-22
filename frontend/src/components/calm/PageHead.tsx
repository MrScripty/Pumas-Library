import type { ReactNode } from 'react';

interface PageHeadProps {
  /** The plugin's mark, such as an `EngineGlyph`. */
  glyph: ReactNode;
  title: string;
  /** Whether the status dot shows the plugin's colour (running, online). */
  on: boolean;
  /** The status line; announced politely when it changes. */
  status: ReactNode;
  statusTestId?: string;
  /** Header actions, such as Start and Stop. */
  actions?: ReactNode;
}

/**
 * A plugin page's header, shared by engine pages and the Sharing view: the
 * mark, the name, a one-line status and the page's main actions.
 */
export function PageHead({ glyph, title, on, status, statusTestId, actions }: PageHeadProps) {
  return (
    <div className="p-head">
      {glyph}
      <div>
        <h1>{title}</h1>
        <div className="state" role="status" data-testid={statusTestId}>
          <i className={on ? 'on' : ''} aria-hidden="true" />
          {status}
        </div>
      </div>
      {actions && <div className="end">{actions}</div>}
    </div>
  );
}
