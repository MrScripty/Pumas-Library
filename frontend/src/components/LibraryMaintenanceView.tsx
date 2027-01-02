/**
 * Library maintenance, a page of the library: link health, library volumes,
 * migration reports, model card backfill, source lookups, saved S3 sources
 * and generated files. Each panel owns its own backend reads and actions.
 */

import { useEffect, useRef } from 'react';
import { ArrowLeft } from 'lucide-react';
import { LinkHealthStatus } from './LinkHealthStatus';
import { LibraryVolumesPanel } from './LibraryVolumesPanel';
import { MigrationReportsPanel } from './MigrationReportsPanel';
import { LibraryCompanionBackfillPanel } from './LibraryCompanionBackfillPanel';
import { SourceLookupPanel } from './SourceLookupPanel';
import { S3SavedSourcesPanel } from './S3SavedSourcesPanel';
import { GeneratedArtifactsPanel } from './GeneratedArtifactsPanel';
import { HfCacheSizePanel } from './HfCacheSizePanel';
import { LocalOllamaPanel } from './LocalOllamaPanel';

interface LibraryMaintenanceViewProps {
  /** The page is on screen. It stays mounted while hidden so panel runs keep going. */
  isShown: boolean;
  /** Active version tag for the link health check. */
  activeVersion?: string | null;
  onModelsImported?: () => Promise<void> | void;
  /** The build runs models itself, so it may have run a local Ollama. */
  runsModels?: boolean;
  /** Opens an engine's page at its versions. */
  onOpenRuntimeInstall?: (appId: string) => void;
  onBack: () => void;
}

export function LibraryMaintenanceView({ isShown, activeVersion, onModelsImported, runsModels = false, onOpenRuntimeInstall, onBack }: LibraryMaintenanceViewProps) {
  const headingRef = useRef<HTMLHeadingElement>(null);

  // The control that opened this page is now hidden, so focus starts at its heading.
  useEffect(() => {
    if (isShown) {
      headingRef.current?.focus();
    }
  }, [isShown]);

  return (
    <>
      <div className="view-head">
        <div>
          {/* The rail also has a "Library"; this one goes back to where the list was. */}
          <button type="button" className="btn quiet back" aria-label="Back to Library" onClick={onBack}>
            <ArrowLeft className="i sm" aria-hidden="true" />
            Library
          </button>
          <h1 ref={headingRef} tabIndex={-1}>Library maintenance</h1>
          <div className="sub">
            Links into engine folders, library volumes, migration reports, model card backfill, source lookups, saved S3 sources, generated files and the Hugging Face cache.
          </div>
        </div>
      </div>
      <div className="section">
        {/* The panels carry their own h3 headings; this keeps the outline h1 > h2 > h3. */}
        <h2 className="sr-only">Maintenance tools</h2>
        <div className="panel" style={{ display: 'grid', gap: 12 }}>
          <LinkHealthStatus activeVersion={activeVersion} />
          <LibraryVolumesPanel isShown={isShown} />
          <MigrationReportsPanel />
          <LibraryCompanionBackfillPanel />
          <SourceLookupPanel onChanged={onModelsImported} />
          <S3SavedSourcesPanel onImported={onModelsImported} isShown={isShown} />
          <GeneratedArtifactsPanel />
          <HfCacheSizePanel />
          {runsModels && <LocalOllamaPanel isShown={isShown} onOpenRuntimeInstall={onOpenRuntimeInstall} />}
        </div>
      </div>
    </>
  );
}
