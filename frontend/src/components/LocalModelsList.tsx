/**
 * The library's model list: a Starred group, then one group per model kind,
 * or the single group the Filter menu selects (running, downloading, one kind).
 */

import { useMemo, useState, type ReactNode } from 'react';
import type { ModelDeletionState } from '../hooks/useModelLibraryActions';
import type { ModelCategory, ModelInfo, RelatedModelsState } from '../types/apps';
import type { RouterProfileSyncStatus, ServedModelStatus } from '../types/api-serving';
import type { ServingControlObservation } from '../hooks/useServingStatus';
import { modelCategoryLabel } from '../utils/modelCategories';
import { projectServingState, type ModelServingState } from './modelServingState';
import { LocalModelRow, type RowEngineInfo } from './LocalModelRow';
import { LocalModelsEmptyState } from './LocalModelsEmptyState';
import {
  RuntimeInstallFailureRow,
  RuntimeInstallRow,
  type RuntimeInstallFailureView,
  type RuntimeInstallView,
} from './RuntimeInstallRow';
import { ModelMetadataModal } from './ModelMetadataModal';
import { modelLocation, useLibraryVolumes } from '../hooks/useLibraryVolumes';
import type { LibraryFilter } from './calm/navigation';

const EMPTY_SERVED: ServedModelStatus[] = [];
const EMPTY_ROUTER_PROFILES: RouterProfileSyncStatus[] = [];
const KNOWN_EMPTY: ServingControlObservation = { kind: 'known', rows: [] };
const NO_RUNTIME_INSTALLS: readonly RuntimeInstallView[] = [];
const NO_RUNTIME_INSTALL_FAILURES: readonly RuntimeInstallFailureView[] = [];
const providerAsName = (provider: string): RowEngineInfo => ({ name: provider, iconSrc: '' });

interface LibraryGroup {
  key: string;
  title: string;
  models: ModelInfo[];
}

/** The groups a filter shows. Pure, so the Filter menu counts and the list agree. */
export function groupLibrary(
  modelGroups: readonly ModelCategory[],
  filter: LibraryFilter,
  starredModels: ReadonlySet<string>,
  serving: ModelServingState
): LibraryGroup[] {
  const all = modelGroups.flatMap((group) => group.models);
  if (filter === 'running') {
    const running = all.filter((model) => serving.loadedById.has(model.id) || serving.loadingIds.has(model.id));
    return running.length ? [{ key: 'running', title: 'Running now', models: running }] : [];
  }
  if (filter === 'downloads') {
    const downloading = all.filter((model) => model.isDownloading || model.provenance === 'activity');
    return downloading.length ? [{ key: 'downloads', title: 'Downloading', models: downloading }] : [];
  }
  if (typeof filter === 'object') {
    const group = modelGroups.find((candidate) => candidate.category === filter.kind);
    return group && group.models.length
      ? [{ key: group.category, title: modelCategoryLabel(group.category), models: group.models }]
      : [];
  }
  const starred = all.filter((model) => starredModels.has(model.id));
  const groups: LibraryGroup[] = starred.length ? [{ key: 'starred', title: 'Starred', models: starred }] : [];
  for (const group of modelGroups) {
    const rest = group.models.filter((model) => !starredModels.has(model.id));
    if (rest.length) {
      groups.push({ key: group.category, title: modelCategoryLabel(group.category), models: rest });
    }
  }
  return groups;
}

interface LocalModelsListProps {
  modelGroups: ModelCategory[];
  filter?: LibraryFilter;
  servedModels?: ServedModelStatus[];
  routerProfiles?: RouterProfileSyncStatus[];
  servingControlObservation?: ServingControlObservation;
  starredModels: Set<string>;
  excludedModels: Set<string>;
  onToggleStar: (modelId: string) => void;
  onToggleLink: (modelId: string) => void;
  selectedAppId: string | null;
  totalModels: number;
  hasFilters: boolean;
  onClearFilters?: () => void;
  relatedModelsById: Record<string, RelatedModelsState>;
  expandedRelated: Set<string>;
  onToggleRelated: (modelId: string) => void;
  onOpenRelatedUrl: (url: string) => void;
  onPauseDownload?: (downloadKey: string) => void;
  onResumeDownload?: (downloadKey: string) => void;
  onCancelDownload?: (downloadKey: string) => void;
  onRecoverPartialDownload?: (model: ModelInfo) => void;
  /** Checks a partial download again: the backend reassesses it. */
  onCheckRecoveryAgain?: (modelId: string) => void | Promise<void>;
  recoveringPartialModelIds?: Set<string>;
  downloadErrors?: Record<string, string>;
  deletionStateByModelId?: Record<string, ModelDeletionState>;
  onDeleteModel?: (modelId: string) => void | Promise<void>;
  onConvertModel?: (model: ModelInfo) => void;
  onServeModel?: (model: ModelInfo) => void;
  renderStopControl?: (model: ModelInfo, served: ServedModelStatus) => ReactNode;
  engineInfo?: (provider: string) => RowEngineInfo;
  onChooseExistingLibrary?: () => Promise<void> | void;
  isChoosingExistingLibrary?: boolean;
  /** Runtime installations in progress; the Downloads filter lists them first. */
  runtimeInstalls?: readonly RuntimeInstallView[];
  /** Failed runtime install attempts; listed with the installs until dismissed. */
  runtimeInstallFailures?: readonly RuntimeInstallFailureView[];
  /** Opens a runtime's version manager, where its install's progress is. */
  onOpenRuntimeInstall?: (appId: string) => void;
  /** Asks the backend to forget a failed attempt; resolves to the reason it did not. */
  onDismissRuntimeInstallFailure?: (appId: string, startedAt: string) => Promise<string | null>;
  /** Why the runtime install list could not be read again, if it could not. */
  runtimeInstallsError?: string | null;
}

export function LocalModelsList({
  modelGroups,
  filter = 'all',
  servedModels = EMPTY_SERVED,
  routerProfiles = EMPTY_ROUTER_PROFILES,
  servingControlObservation = KNOWN_EMPTY,
  starredModels,
  excludedModels,
  onToggleStar,
  onToggleLink,
  selectedAppId,
  totalModels,
  hasFilters,
  onClearFilters,
  relatedModelsById,
  expandedRelated,
  onToggleRelated,
  onOpenRelatedUrl,
  onPauseDownload,
  onResumeDownload,
  onCancelDownload,
  onRecoverPartialDownload,
  onCheckRecoveryAgain,
  recoveringPartialModelIds,
  downloadErrors,
  deletionStateByModelId,
  onDeleteModel,
  onConvertModel,
  onServeModel,
  renderStopControl,
  engineInfo = providerAsName,
  onChooseExistingLibrary,
  isChoosingExistingLibrary = false,
  runtimeInstalls = NO_RUNTIME_INSTALLS,
  runtimeInstallFailures = NO_RUNTIME_INSTALL_FAILURES,
  onOpenRuntimeInstall,
  onDismissRuntimeInstallFailure,
  runtimeInstallsError = null,
}: LocalModelsListProps) {
  const serving = useMemo(
    () => projectServingState(servedModels, routerProfiles, servingControlObservation),
    [routerProfiles, servedModels, servingControlObservation]
  );
  const [metadataModal, setMetadataModal] = useState<{ modelId: string; modelName: string } | null>(null);
  const volumes = useLibraryVolumes();
  const groups = useMemo(
    () => groupLibrary(modelGroups, filter, starredModels, serving),
    [filter, modelGroups, serving, starredModels]
  );

  const pendingProfiles = routerProfiles.filter((profile) => profile.catalog_state === 'pending');
  const unavailableProfiles = routerProfiles.filter((profile) => profile.observation_state !== 'current');
  const profileNotices = (
    <>
      {servingControlObservation.kind === 'unavailable' && (
        <p role="status" className="message warn">
          Serving status unavailable. The last observed model state is retained, but its load state cannot be confirmed.
        </p>
      )}
      {unavailableProfiles.map((profile) => (
        <p key={`unavailable:${profile.profile_id}`} role="status" className="message warn">
          Router status unavailable for profile {profile.profile_id}.
        </p>
      ))}
      {pendingProfiles.map((profile) => (
        <p key={`pending:${profile.profile_id}`} role="status" className="message warn">
          Library changes pending profile restart for {profile.profile_id}.
        </p>
      ))}
    </>
  );

  const listedRuntimeInstalls = filter === 'downloads' ? runtimeInstalls : NO_RUNTIME_INSTALLS;
  // A failure is dismissed through the backend; without that path it is not listed.
  const listedRuntimeFailures = filter === 'downloads' && onDismissRuntimeInstallFailure
    ? runtimeInstallFailures
    : NO_RUNTIME_INSTALL_FAILURES;
  const runtimeRowCount = listedRuntimeInstalls.length + listedRuntimeFailures.length;

  if (groups.length === 0 && runtimeRowCount === 0) {
    if (filter === 'running') {
      return <>{profileNotices}<p className="note">Nothing is running. Use the run button on a model to start it.</p></>;
    }
    if (filter === 'downloads') {
      return <>{profileNotices}<p className="note">No downloads in progress.</p></>;
    }
    return (
      <>
      {profileNotices}
      <LocalModelsEmptyState
        totalModels={totalModels}
        hasFilters={hasFilters}
        onClearFilters={onClearFilters}
        onChooseExistingLibrary={onChooseExistingLibrary}
        isChoosingExistingLibrary={isChoosingExistingLibrary}
      />
      </>
    );
  }

  // One grid for every group: rows share its columns through subgrid, so a
  // row's content (a long name, more actions) cannot move another's columns.
  return (
    <>
      {profileNotices}
      <div className="lib-list">
      {runtimeRowCount > 0 && (
        <section className="lib-group" aria-labelledby="group-runtime-installs">
          <h2 className="lib-group-h" id="group-runtime-installs">
            Runtimes <span className="n">{runtimeRowCount}</span>
          </h2>
          <ul className="rows">
            {listedRuntimeInstalls.map((install) => (
              <RuntimeInstallRow key={install.appId} install={install} onOpen={onOpenRuntimeInstall}
                stale={runtimeInstallsError} />
            ))}
            {onDismissRuntimeInstallFailure && listedRuntimeFailures.map((failure) => (
              <RuntimeInstallFailureRow key={`failure:${failure.appId}:${failure.startedAt}`} failure={failure}
                onOpen={onOpenRuntimeInstall} onDismiss={onDismissRuntimeInstallFailure} stale={runtimeInstallsError} />
            ))}
          </ul>
        </section>
      )}
      {groups.map((group) => (
        <section key={group.key} className="lib-group" aria-labelledby={`group-${group.key}`}>
          <h2 className="lib-group-h" id={`group-${group.key}`}>
            {group.title} <span className="n">{group.models.length}</span>
          </h2>
          <ul className="rows">
            {group.models.map((model) => {
              const served = serving.loadedById.get(model.id) ?? null;
              return (
                <LocalModelRow
                  key={model.id}
                  downloadErrors={downloadErrors}
                  deletionState={deletionStateByModelId?.[model.id]}
                  excludedModels={excludedModels}
                  expandedRelated={expandedRelated}
                  model={model}
                  isLoading={serving.loadingIds.has(model.id)}
                  isServingUnavailable={serving.unavailableIds.has(model.id)}
                  recoveringPartialModelIds={recoveringPartialModelIds}
                  relatedModelsById={relatedModelsById}
                  selectedAppId={selectedAppId}
                  servedStatus={served}
                  starredModels={starredModels}
                  engineInfo={engineInfo}
                  stopControl={served && renderStopControl ? renderStopControl(model, served) : undefined}
                  location={modelLocation(volumes.report, model.id)}
                  onCancelDownload={onCancelDownload}
                  onCheckRecoveryAgain={onCheckRecoveryAgain}
                  onDeleteModel={onDeleteModel}
                  onConvertModel={onConvertModel}
                  onOpenMetadata={(modelId, modelName) => setMetadataModal({ modelId, modelName })}
                  onOpenRelatedUrl={onOpenRelatedUrl}
                  onPauseDownload={onPauseDownload}
                  onRecoverPartialDownload={onRecoverPartialDownload}
                  onResumeDownload={onResumeDownload}
                  onServeModel={onServeModel}
                  onToggleLink={onToggleLink}
                  onToggleRelated={onToggleRelated}
                  onToggleStar={onToggleStar}
                />
              );
            })}
          </ul>
        </section>
      ))}
      </div>

      {metadataModal && (
        <ModelMetadataModal
          modelId={metadataModal.modelId}
          modelName={metadataModal.modelName}
          onClose={() => setMetadataModal(null)}
        />
      )}
    </>
  );
}
