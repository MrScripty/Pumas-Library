import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Bookmark,
  Cable,
  CircleArrowUp,
  Copy,
  Cpu,
  Gpu,
  Link2,
  MemoryStick,
  Play,
  Power,
  ScrollText,
  Settings2,
  Split,
  Unlink2,
} from 'lucide-react';
import { getElectronAPI } from '../../api/adapter';
import type { ModelInfo } from '../../types/apps';
import type { ServedModelStatus } from '../../types/api-serving';
import type { AppVersionState } from '../../utils/appVersionState';
import { latestStableRelease } from '../../utils/releaseListing';
import { modelCategoryLabel } from '../../utils/modelCategories';
import { getLogger } from '../../utils/logger';
import { VersionManagementPanel } from '../app-panels/VersionManagementPanel';
import { RuntimeProfileSettingsSection } from '../app-panels/sections/RuntimeProfileSettingsSection';
import { OllamaModelSection } from '../app-panels/sections/OllamaModelSection';
import { Tooltip } from '../ui';
import { EngineGlyph, hueStyle } from './EngineGlyph';
import { engineMemory, engineStateText, type Engine } from './engines';
import { formatGb, formatTokens } from './format';
import { KindIcon } from './kinds';
import { DEVICE_MODE_LABELS } from './runPanelModel';

const logger = getLogger('EnginePage');

/** A preset being made so a model can run: the run panel waits for it. */
export interface PresetSetup {
  /** Distinct for each request, so asking again on this page reopens the editor. */
  request: number;
  modelName: string;
  onSaved: (profileId: string) => void;
  onCancel: () => void;
}

interface EnginePageProps {
  engine: Engine;
  versions: AppVersionState;
  showVersionManager: boolean;
  onShowVersionManager: (show: boolean) => void;
  diskSpacePercent: number | null;
  libraryModels: readonly ModelInfo[];
  excludedModels: Set<string>;
  /** Engines the shell starts itself without a preset (legacy Ollama/Torch processes). */
  legacyProcess: { running: boolean; busy: boolean; onStart: () => void; onStop: () => void; onOpenLog: () => void } | null;
  /** Library link exclusions are kept per engine; the toggle shows them. */
  onToggleLink: (modelId: string) => void;
  onRun: (model: ModelInfo, provider: Engine['provider']) => void;
  onStopServed: (row: ServedModelStatus) => React.ReactNode;
  onCopy: (text: string, what: string) => void;
  onProfilesChanged: () => void;
  presetSetup?: PresetSetup | null;
}

function placementIcon(row: ServedModelStatus) {
  if (row.device_mode === 'cpu') return <Cpu className="i xs" aria-hidden="true" />;
  if (row.device_mode === 'hybrid') return <Split className="i xs" aria-hidden="true" />;
  return <Gpu className="i xs" aria-hidden="true" />;
}

/**
 * One engine: what it is doing, its facts, what it has loaded, which library
 * models it opens, its presets and versions. Everything is discovered; the
 * only engine-specific section is Ollama's own model list, which the
 * backend exposes as a separate API.
 */
export function EnginePage({
  engine,
  versions,
  showVersionManager,
  onShowVersionManager,
  diskSpacePercent,
  libraryModels,
  excludedModels,
  legacyProcess,
  onToggleLink,
  onRun,
  onStopServed,
  onCopy,
  onProfilesChanged,
  presetSetup = null,
}: EnginePageProps) {
  const presetsRef = useRef<HTMLElement | null>(null);
  const setupRequest = presetSetup?.request ?? null;
  // Bring the presets into view for each request, also when this page is
  // already open (the run panel was opened from it).
  useEffect(() => {
    if (setupRequest !== null) {
      presetsRef.current?.scrollIntoView({ block: 'start', behavior: 'smooth' });
    }
  }, [setupRequest]);
  const [lifecycleError, setLifecycleError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const hue = hueStyle(engine.provider);
  const memory = engineMemory(engine);
  const loaded = engine.served;
  const formats = useMemo(() => new Set<string>(engine.descriptor.artifact_formats), [engine.descriptor]);
  // Listing filter only: the run panel asks the backend for the verdict.
  const canOpen = useMemo(() => {
    const loadedIds = new Set(engine.served.map((row) => row.model_id));
    return libraryModels.filter(
      (model) =>
        !model.isDownloading &&
        model.provenance !== 'activity' &&
        !loadedIds.has(model.id) &&
        formats.has((model.primaryFormat ?? model.format ?? '').toLowerCase())
    );
  }, [engine.served, formats, libraryModels]);
  const latest = latestStableRelease(versions.availableVersions)?.tagName ?? null;
  const updateAvailable = Boolean(latest && versions.isSupported && !versions.installedVersions.includes(latest));
  const running = engine.state === 'running' || engine.state === 'starting' || Boolean(legacyProcess?.running);
  // Presets the backend reports running, plus any serving a loaded model.
  const runningProfileIds = [
    ...new Set([
      ...engine.statuses
        .filter((status) => status.state === 'running' || status.state === 'starting')
        .map((status) => status.profile_id),
      ...engine.served.map((row) => row.profile_id),
    ]),
  ];
  const startProfile =
    engine.profiles.find((profile) => profile.management_mode === 'managed' && profile.enabled) ?? null;
  const logPath = engine.statuses.find((status) => status.log_path)?.log_path ?? null;
  const modes = engine.descriptor.provider_modes;

  const lifecycle = async (action: 'start' | 'stop') => {
    const api = getElectronAPI();
    setLifecycleError(null);
    if (legacyProcess && engine.profiles.length === 0) {
      if (action === 'start') legacyProcess.onStart();
      else legacyProcess.onStop();
      return;
    }
    if (!api) return;
    setBusy(true);
    try {
      if (action === 'start') {
        if (!startProfile) {
          setLifecycleError('Add a managed preset below before starting this engine.');
          return;
        }
        const response = await api.launch_runtime_profile(startProfile.profile_id);
        if (!response.success) {
          setLifecycleError(response.error ?? `${engine.name} did not start.`);
        }
      } else {
        for (const profileId of runningProfileIds) {
          const response = await api.stop_runtime_profile(profileId);
          if (!response.success) {
            setLifecycleError(`${engine.name} did not stop.`);
          }
        }
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      logger.warn('Engine lifecycle request failed', { provider: engine.provider, action, error: message });
      setLifecycleError(message);
    } finally {
      setBusy(false);
      onProfilesChanged();
    }
  };

  const openLog = async () => {
    if (logPath) {
      const api = getElectronAPI();
      try {
        await api?.open_path(logPath);
      } catch (error) {
        setLifecycleError(error instanceof Error ? error.message : String(error));
      }
    } else {
      legacyProcess?.onOpenLog();
    }
  };

  if (engine.state === 'missing') {
    return (
      <div className="view" style={hue}>
        <div className="empty">
          <EngineGlyph provider={engine.provider} iconSrc={engine.iconSrc} label={engine.name} state="missing" />
          <h1>{engine.name} is not installed</h1>
          <p>{engine.description ?? 'Install a version to run models with this engine.'}</p>
        </div>
        <section className="section" aria-label={`${engine.name} versions`} style={{ maxWidth: 720, margin: '24px auto 0' }}>
          <VersionManagementPanel
            appDisplayName={engine.name}
            versions={versions}
            showManager={showVersionManager}
            onShowManager={onShowVersionManager}
            diskSpacePercent={diskSpacePercent}
          />
          {!showVersionManager && versions.isSupported && (
            <div style={{ display: 'flex', justifyContent: 'center', marginTop: 12 }}>
              <button type="button" className="btn primary" onClick={() => onShowVersionManager(true)}>
                Choose a version to install
              </button>
            </div>
          )}
        </section>
      </div>
    );
  }

  if (showVersionManager) {
    return (
      <div className="view" style={hue}>
        <VersionManagementPanel
          appDisplayName={engine.name}
          versions={versions}
          showManager={showVersionManager}
          onShowManager={onShowVersionManager}
          diskSpacePercent={diskSpacePercent}
        />
      </div>
    );
  }

  return (
    <div className="view" style={hue}>
      <div className="p-head">
        <EngineGlyph
          provider={engine.provider}
          iconSrc={engine.iconSrc}
          label={engine.name}
          state={engine.state}
          pip={engine.pip}
        />
        <div>
          <h1>{engine.name}</h1>
          <div className="state" role="status">
            <i className={running ? 'on' : ''} aria-hidden="true" />
            {engineStateText(engine)}
          </div>
        </div>
        <div className="end">
          {(logPath || legacyProcess) && (
            <button type="button" className="btn" onClick={() => void openLog()}>
              <ScrollText className="i sm" aria-hidden="true" />
              Log
            </button>
          )}
          {running ? (
            <Tooltip content="Stops the engine and unloads its models">
              <button type="button" className="btn" onClick={() => void lifecycle('stop')} disabled={busy || legacyProcess?.busy}>
                <Power className="i sm" aria-hidden="true" />
                Stop
              </button>
            </Tooltip>
          ) : (
            <button
              type="button"
              className="btn primary"
              onClick={() => void lifecycle('start')}
              disabled={busy || legacyProcess?.busy || (!startProfile && !legacyProcess)}
            >
              <Power className="i sm" aria-hidden="true" />
              Start
            </button>
          )}
        </div>
      </div>
      {(lifecycleError || engine.lastError) && (
        <p className="message error" role="alert">
          {lifecycleError ?? engine.lastError}
        </p>
      )}

      <dl className="facts">
        <div className="fact">
          <dt>
            <Bookmark className="i xs" aria-hidden="true" />
            Version
          </dt>
          <dd>
            {versions.isSupported ? versions.activeVersion ?? 'None active' : 'Not version managed'}
            {updateAvailable && latest && (
              <button type="button" className="btn quiet" style={{ height: 24, padding: '0 6px', color: 'var(--hue)' }} onClick={() => onShowVersionManager(true)}>
                <CircleArrowUp className="i xs" aria-hidden="true" />
                {latest}
              </button>
            )}
          </dd>
        </div>
        <div className="fact">
          <dt>
            <Cable className="i xs" aria-hidden="true" />
            Address for apps
          </dt>
          <dd>
            {engine.endpointUrl ? (
              <>
                <span className="mono">{engine.endpointUrl}</span>
                <Tooltip content="Copy">
                  <button
                    type="button"
                    className="act"
                    style={{ width: 26, height: 26 }}
                    aria-label={`Copy ${engine.endpointUrl}`}
                    onClick={() => onCopy(engine.endpointUrl ?? '', 'Address')}
                  >
                    <Copy className="i xs" aria-hidden="true" />
                  </button>
                </Tooltip>
              </>
            ) : (
              <span className="note">Shown while running</span>
            )}
          </dd>
        </div>
        <div className="fact">
          <dt>
            <MemoryStick className="i xs" aria-hidden="true" />
            Memory in use
          </dt>
          <dd>
            {memory.vramBytes || memory.ramBytes
              ? `${formatGb(memory.vramBytes)} GPU, ${formatGb(memory.ramBytes)} system`
              : loaded.length
                ? 'Not reported'
                : 'None'}
          </dd>
        </div>
        <div className="fact">
          <dt>
            <Settings2 className="i xs" aria-hidden="true" />
            Runs
          </dt>
          <dd>
            {engine.descriptor.artifact_formats.map((format) => format.toUpperCase()).join(', ') || 'No local files'}
            {modes.length > 1 ? `, ${modes.length} modes` : ''}
          </dd>
        </div>
      </dl>

      <section className="section" aria-labelledby="engine-loaded">
        <div className="sec-h">
          <h2 id="engine-loaded">Loaded now</h2>
          <p>{loaded.length ? 'Using memory and ready for requests' : 'Nothing loaded'}</p>
        </div>
        {loaded.length > 0 && (
          <ul className="list">
            {loaded.map((row) => {
              const model = libraryModels.find((candidate) => candidate.id === row.model_id);
              return (
                <li key={`${row.profile_id}:${row.model_id}`} className="li">
                  {model ? <KindIcon category={model.category} /> : <span />}
                  <span className="name">
                    <span className="n1">{model?.name ?? row.model_alias ?? row.model_id}</span>
                    <span className="n2">{row.load_state === 'loaded' ? 'Ready' : row.load_state}</span>
                  </span>
                  <span className="meta">
                    <span>
                      {placementIcon(row)}
                      {DEVICE_MODE_LABELS[row.device_mode]}
                    </span>
                    {row.context_size ? <span>{formatTokens(row.context_size)} context</span> : null}
                    {row.memory_bytes ? <span>{formatGb(row.memory_bytes)}</span> : null}
                  </span>
                  {row.load_state === 'loaded' ? onStopServed(row) : <span />}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section className="section" aria-labelledby="engine-models">
        <div className="sec-h">
          <h2 id="engine-models">Library models it can open</h2>
          <p>{canOpen.length} in {[...formats].map((f) => f.toUpperCase()).join(', ')}; the link toggle hides a model from this engine</p>
        </div>
        <ul className="list">
          {canOpen.map((model) => {
            const linked = !excludedModels.has(model.id);
            return (
              <li key={model.id} className="li">
                <KindIcon category={model.category} />
                <span className="name">
                  <span className="n1">{model.name}</span>
                  <span className="n2">
                    {[modelCategoryLabel(model.category), model.quant, model.size ? formatGb(model.size) : null]
                      .filter(Boolean)
                      .join(', ')}
                  </span>
                </span>
                {(
                  <Tooltip content={linked ? `Linked: visible in ${engine.name}` : `Not linked: hidden from ${engine.name}`}>
                    <button
                      type="button"
                      className={`act${linked ? ' on' : ''}`}
                      aria-pressed={linked}
                      aria-label={`Link ${model.name} into ${engine.name}`}
                      onClick={() => onToggleLink(model.id)}
                    >
                      {linked ? <Link2 className="i sm" aria-hidden="true" /> : <Unlink2 className="i sm" aria-hidden="true" />}
                    </button>
                  </Tooltip>
                )}
                <Tooltip content={`Run on ${engine.name}`}>
                  <button
                    type="button"
                    className="act go"
                    aria-label={`Run ${model.name} on ${engine.name}`}
                    onClick={() => onRun(model, engine.provider)}
                  >
                    <Play className="i sm" aria-hidden="true" />
                  </button>
                </Tooltip>
              </li>
            );
          })}
        </ul>
      </section>

      {engine.provider === 'ollama' && engine.endpointUrl && (
        <section className="section" aria-label="Models registered in Ollama">
          <OllamaModelSection connectionUrl={engine.endpointUrl} isRunning={running} modelGroups={[{ category: 'all', models: [...libraryModels] }]} />
        </section>
      )}

      <section ref={presetsRef} className="section" aria-labelledby="engine-presets">
        <div className="sec-h">
          <h2 id="engine-presets">Presets</h2>
          <p>Saved run settings. Run picks the model’s preset or the default unless you choose another.</p>
        </div>
        {presetSetup && (
          <p className="message" role="status">
            New preset to run {presetSetup.modelName}. Save it to go back to the run panel with it chosen.
          </p>
        )}
        <div className="panel">
          <RuntimeProfileSettingsSection
            provider={engine.provider}
            newPresetRequest={setupRequest}
            onPresetSaved={presetSetup?.onSaved}
            onCancelNewPreset={presetSetup?.onCancel}
          />
        </div>
      </section>

      {versions.isSupported && (
        <section className="section" aria-labelledby="engine-versions">
          <div className="sec-h">
            <h2 id="engine-versions">Versions</h2>
            <p>New starts use the active version; running presets keep theirs.</p>
          </div>
          <div className="panel">
            <VersionManagementPanel
              appDisplayName={engine.name}
              versions={versions}
              showManager={false}
              onShowManager={onShowVersionManager}
              diskSpacePercent={diskSpacePercent}
            />
          </div>
        </section>
      )}
    </div>
  );
}
