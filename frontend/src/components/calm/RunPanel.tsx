import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from 'react';
import {
  ArrowLeft,
  Blocks,
  Check,
  ChevronRight,
  CircleCheck,
  CircleHelp,
  Copy,
  Cpu,
  Gpu,
  LoaderCircle,
  MemoryStick,
  Play,
  SlidersHorizontal,
  Split,
  Square,
  TriangleAlert,
  X,
} from 'lucide-react';
import type { ModelInfo } from '../../types/apps';
import type { ModelRunOptionsDraft, RuntimeDeviceMode } from '../../types/api-runtime-profiles';
import { useRuntimeProfiles } from '../../hooks/useRuntimeProfiles';
import { useServingStatus } from '../../hooks/useServingStatus';
import { profileControlObservation } from '../../hooks/servingStatusProjection';
import { useModelServingActions } from '../model-serve/useModelServingActions';
import { Tooltip } from '../ui';
import { EngineGlyph, hueStyle } from './EngineGlyph';
import type { Engine } from './engines';
import { describeTokens, formatGb, formatTokenCount, formatTokens } from './format';
import type { MemoryPreview } from './MemoryBand';
import type { EngineSetupNeed } from './navigation';
import {
  buildServingConfig,
  contextScalePositions,
  contextSteps,
  exceedsTrainedContext,
  formatServeError,
  nearestStepPosition,
  parseContextEntry,
  parseParallelEntry,
  requestedContextTokens,
  DEVICE_MODE_HINTS,
  DEVICE_MODE_LABELS,
  initialProfileFor,
  placementChoices,
  placementEstimate,
  profileIsRunning,
  profileLaunchesOnServe,
  requestControlsFor,
  runControls,
  serveBlockReason,
  type RunDraft,
} from './runPanelModel';
import { ModelPartsPanel } from '../ModelPartsPanel';
import { useModelParts } from '../useModelParts';
import { useModelRunOptions } from './useModelRunOptions';
import { StopLoading } from './StopLoading';
import { ForceStop, unloadText } from './ForceStop';
import { TryPanel } from './TryPanel';


interface RunPanelProps {
  model: ModelInfo;
  engines: readonly Engine[];
  /** Start on this engine (an engine page's run button). */
  initialProvider?: string | null;
  initialProfileId?: string | null;
  variant?: 'drawer' | 'embedded';
  onClose: () => void;
  onBack?: () => void;
  onOpenEngine: (provider: Engine['provider']) => void;
  /**
   * An engine that can run the model lacks what a run needs first: a version
   * (`install`) or a preset (`preset`).
   */
  onSetUpEngine: (provider: Engine['provider'], need: EngineSetupNeed) => void;
  onCopy: (text: string, what: string) => void;
  onPreviewChange?: (preview: MemoryPreview | null) => void;
  /** What another model is called. */
  nameOf?: (modelId: string) => string;
}

function placementIcon(mode: RuntimeDeviceMode) {
  if (mode === 'cpu') return <Cpu className="i" aria-hidden="true" />;
  if (mode === 'hybrid') return <Split className="i" aria-hidden="true" />;
  if (mode === 'auto') return <SlidersHorizontal className="i" aria-hidden="true" />;
  return <Gpu className="i" aria-hidden="true" />;
}

function StepNumber({ n, done }: { n: number; done: boolean }) {
  return (
    <span className={`num${done ? ' done' : ''}`} aria-hidden="true">
      {done ? <Check className="i xs" /> : n}
    </span>
  );
}

function sentence(text: string): string {
  return text ? text.charAt(0).toUpperCase() + text.slice(1) : text;
}

function FitRow({
  icon,
  label,
  addBytes,
  freeBytes,
  totalBytes,
}: {
  icon: ReactNode;
  label: string;
  addBytes: number;
  freeBytes: number | null;
  totalBytes: number | null;
}) {
  if (totalBytes === null || freeBytes === null || totalBytes <= 0) {
    return null;
  }
  const used = totalBytes - freeBytes;
  const over = addBytes > freeBytes;
  const add = Math.min(addBytes, Math.max(0, freeBytes));
  return (
    <div className="fit-row">
      {icon}
      <span>{label}</span>
      <div className={`bar${over ? ' over' : ''}`} style={{ height: 10 }} aria-hidden="true">
        <span className="seg other" style={{ width: `${(used / totalBytes) * 100}%` }} />
        {addBytes > 0 && (
          <span className="seg ghost" style={{ width: `${Math.max((add / totalBytes) * 100, 1.5)}%` }} />
        )}
      </div>
      <span className="v">
        <b>+{formatGb(addBytes)}</b> <span className="note">of {formatGb(Math.max(0, freeBytes))} free</span>
      </span>
    </div>
  );
}

/**
 * The guided run: 1 engine, 2 where it runs (with the backend's fit check),
 * 3 context length when the engine takes one per load, and further settings
 * folded away. The draft follows the accepted serving-dialog rules: it is
 * initialised once per model and preset, and the requested context of a
 * running instance seeds it without overwriting the user's edits.
 */
export function RunPanel({
  model,
  engines,
  initialProvider,
  initialProfileId,
  variant = 'drawer',
  onClose,
  onBack,
  onOpenEngine,
  onSetUpEngine,
  onCopy,
  onPreviewChange,
  nameOf = (modelId) => modelId,
}: RunPanelProps) {
  const runtimeProfiles = useRuntimeProfiles();
  const servingStatus = useServingStatus();
  const { routerProfiles } = servingStatus;
  const loadedKey = servingStatus.servedModels
    .filter((row) => row.load_state === 'loaded')
    .map((row) => `${row.provider}:${row.model_id}`)
    .join('|');
  const [provider, setProvider] = useState<string | null>(initialProvider ?? null);
  const [profileId, setProfileId] = useState('');
  const [draft, setDraft] = useState<RunDraft>({
    deviceMode: 'auto',
    deviceId: '',
    gpuLayers: '',
    tensorSplit: '',
    contextSize: '',
    parallelRequests: '',
    keepLoaded: true,
    modelAlias: '',
  });
  // The model and preset the draft was initialised for.
  const [draftFor, setDraftFor] = useState<string | null>(null);
  // Whether the context field has focus: a grouped count cut short is not
  // called out while it is still being typed.
  const [contextFocused, setContextFocused] = useState(false);
  // A field removed while focused never blurs; clear the flag with it.
  const contextFieldRef = useCallback((node: HTMLInputElement | null) => {
    if (!node) return undefined;
    return () => setContextFocused(false);
  }, []);
  // The last context entry that was a request (a count or the default): the
  // slider stays there while the field holds something that is not one.
  const [contextAnchor, setContextAnchor] = useState('');
  // Only a primary-button press that began on the slider chooses a stop on
  // release; a right-click or a drag that started elsewhere does not.
  const sliderPressRef = useRef(false);
  const draftTargetRef = useRef<{ key: string; contextEdited: boolean; contextHydrated: boolean } | null>(null);
  const firstEngineRef = useRef<HTMLInputElement | null>(null);

  const engine = engines.find((candidate) => candidate.provider === provider);
  const descriptor = engine?.descriptor;
  const providerProfiles = useMemo(
    () => runtimeProfiles.profiles.filter((profile) => profile.provider === provider),
    [provider, runtimeProfiles.profiles]
  );

  // Choose the preset for the selected engine.
  useEffect(() => {
    if (!provider) return;
    if (providerProfiles.some((profile) => profile.profile_id === profileId)) return;
    const initial = initialProfileFor({
      provider,
      modelId: model.id,
      profiles: runtimeProfiles.profiles,
      statuses: runtimeProfiles.statuses,
      routes: runtimeProfiles.routes,
      defaultProfileId: runtimeProfiles.defaultProfileId,
      descriptor,
      preferredProfileId: provider === initialProvider ? initialProfileId : null,
    });
    setProfileId(initial?.profile_id ?? '');
  }, [
    descriptor,
    initialProfileId,
    initialProvider,
    model.id,
    profileId,
    provider,
    providerProfiles,
    runtimeProfiles.defaultProfileId,
    runtimeProfiles.profiles,
    runtimeProfiles.routes,
    runtimeProfiles.statuses,
  ]);

  const selectedProfile = providerProfiles.find((profile) => profile.profile_id === profileId);
  const draftTarget = selectedProfile
    ? `${model.id}\0${selectedProfile.profile_id}\0${selectedProfile.provider}\0${selectedProfile.provider_mode}`
    : null;
  // Initialise the draft once per model and preset while rendering, so the
  // panel never commits, and never accepts input, against the previous
  // preset's draft. (Doing this in an effect let an edit made before the
  // effect ran be overwritten.)
  if (selectedProfile && draftTarget !== draftFor) {
    setDraftFor(draftTarget);
    setContextAnchor('');
    setDraft({
      deviceMode: selectedProfile.device.mode,
      deviceId: selectedProfile.device.device_id ?? '',
      gpuLayers: selectedProfile.device.gpu_layers?.toString() ?? '',
      tensorSplit: selectedProfile.device.tensor_split?.join(',') ?? '',
      contextSize: '',
      parallelRequests: '',
      keepLoaded: true,
      modelAlias: '',
    });
  }
  const allowed = requestControlsFor(descriptor, selectedProfile);
  const controls = runControls(allowed, draft.deviceMode);
  const effectiveMode: RuntimeDeviceMode = controls.deviceMode
    ? draft.deviceMode
    : (selectedProfile?.device.mode ?? 'auto');

  // The run being set up, so the backend answers for its context and
  // parallel requests; only values the run would request are sent.
  const draftContext = controls.contextSize ? requestedContextTokens(parseContextEntry(draft.contextSize)) : null;
  const draftParallel = controls.parallelRequests ? parseParallelEntry(draft.parallelRequests) : null;
  // Read by value: a new object each render with the same fields is no change.
  const runOptionsDraft: ModelRunOptionsDraft | undefined = selectedProfile
    ? {
        profile_id: selectedProfile.profile_id,
        device_mode: effectiveMode,
        context_size: draftContext,
        parallel_requests: draftParallel?.kind === 'count' ? draftParallel.count : null,
      }
    : undefined;
  const runOptions = useModelRunOptions(model.id, loadedKey, runOptionsDraft);
  const options = runOptions.options;
  // The files the chosen engine loads this model from, when it takes several.
  const modelParts = useModelParts(model.id, {
    profileId: selectedProfile?.profile_id,
    candidates: false,
    revision: loadedKey,
  });
  const engineParts = modelParts.parts?.runtimes.find((entry) => entry.provider === provider);
  const partsNeeded = engineParts?.state === 'incomplete' || engineParts?.state === 'invalid';
  const [connecting, setConnecting] = useState(false);
  // Keyboard focus follows the switch between running and connecting.
  const partsBackRef = useRef<HTMLButtonElement>(null);
  const partsOpenRef = useRef<HTMLButtonElement>(null);
  const wasConnecting = useRef(false);
  useEffect(() => {
    if (connecting) partsBackRef.current?.focus();
    else if (wasConnecting.current) partsOpenRef.current?.focus();
    wasConnecting.current = connecting;
  }, [connecting]);
  const runOptionFor = useCallback(
    (provider: string) => options?.providers.find((entry) => entry.provider === provider),
    [options]
  );

  // Pick an engine once the backend has said which can run the model:
  // a running one, then one with a preset that starts itself, then any runnable.
  useEffect(() => {
    if (provider || !options) {
      return;
    }
    const runnable = engines.filter((engine) => runOptionFor(engine.provider)?.runnable && engine.state !== 'missing');
    const pick =
      runnable.find((engine) => engine.state === 'running' && engine.profiles.length) ??
      runnable.find((engine) => engine.profiles.some((profile) => profileLaunchesOnServe(profile, engine.descriptor))) ??
      runnable.find((engine) => engine.profiles.length) ??
      runnable[0];
    if (pick) {
      setProvider(pick.provider);
    }
  }, [engines, options, provider, runOptionFor]);

  const observation = useMemo(
    () =>
      selectedProfile
        ? profileControlObservation(servingStatus.controlObservation, routerProfiles, selectedProfile.profile_id)
        : { kind: 'unavailable' as const, message: 'Choose an engine before running' },
    [routerProfiles, selectedProfile, servingStatus.controlObservation]
  );
  const actions = useModelServingActions(
    model.id,
    {
      profileId,
      provider: selectedProfile?.provider,
      providerMode: selectedProfile?.provider_mode,
    },
    servingStatus.servedModels,
    observation
  );

  // Seed the context from a running instance's request, once per model and
  // preset, without overwriting an edit.
  useEffect(() => {
    if (!selectedProfile || !draftTarget) return;
    if (draftTargetRef.current?.key !== draftTarget) {
      draftTargetRef.current = { key: draftTarget, contextEdited: false, contextHydrated: false };
    }
    const target = draftTargetRef.current;
    const requested =
      observation.kind === 'known'
        ? observation.rows.find(
            (row) =>
              row.model_id === model.id &&
              row.profile_id === selectedProfile.profile_id &&
              row.provider === selectedProfile.provider &&
              ['requested', 'loading', 'loaded', 'unloading'].includes(row.load_state)
          )?.context_size
        : undefined;
    if (!target.contextEdited && !target.contextHydrated && typeof requested === 'number') {
      target.contextHydrated = true;
      setDraft((current) => ({ ...current, contextSize: requested.toString() }));
      setContextAnchor(requested.toString());
    }
  }, [draftTarget, model.id, observation, selectedProfile]);

  const update = (patch: Partial<RunDraft>) => setDraft((current) => ({ ...current, ...patch }));
  const setContext = (value: string) => {
    if (draftTarget) {
      const current = draftTargetRef.current;
      draftTargetRef.current = {
        key: draftTarget,
        contextEdited: true,
        contextHydrated: current?.key === draftTarget && current.contextHydrated,
      };
    }
    update({ contextSize: value });
    if (parseContextEntry(value).kind !== 'invalid') {
      setContextAnchor(value);
    }
  };

  const runOption = provider ? runOptionFor(provider) : undefined;
  const estimate = placementEstimate(runOption, effectiveMode);
  const choices = placementChoices(descriptor, runtimeProfiles.profiles, provider ?? '', controls.deviceMode);
  const aliasRequired = servingStatus.servedModels.some(
    (row) => row.model_id === model.id && row.load_state !== 'failed' && row.profile_id !== profileId
  );
  const aliasError =
    aliasRequired && !draft.modelAlias.trim()
      ? 'Another engine already serves this model. Give this one a different name for apps.'
      : null;
  const blockReason = serveBlockReason({
    profileError: runtimeProfiles.error,
    profilesLoading: runtimeProfiles.isLoading,
    profile: selectedProfile,
    statuses: runtimeProfiles.statuses,
    descriptor,
    runOption,
  });
  // Matches the accepted serve control: no new start while a request is
  // unconfirmed or the serving status cannot be observed.
  const servingUnobservable =
    actions.isUnavailable || observation.kind === 'unavailable' || actions.actionPhase === 'uncertain';
  const startBlocked = actions.isLoading || servingUnobservable || actions.actionPhase !== 'idle';
  const served = actions.servedStatus;
  // The full served row carries the endpoint and memory the control row omits.
  const servedRow = servingStatus.servedModels.find(
    (row) =>
      row.model_id === model.id &&
      row.profile_id === served?.profile_id &&
      row.provider === served.provider &&
      row.load_state === 'loaded'
  );
  const load = servingStatus.snapshot?.loads?.find((row) => row.model_id === model.id && row.profile_id === profileId);
  const unload = servingStatus.snapshot?.unloads?.find(
    (row) => row.model_id === model.id && row.profile_id === profileId
  );
  const isRunning = served?.load_state === 'loaded';
  const isLoading = actions.isLoading || actions.actionPhase === 'starting';
  const failedUnload = servingStatus.snapshot?.failed_unloads?.find(
    (row) => row.model_id === model.id && row.profile_id === profileId
  );
  const stopFailure = failedUnload?.reason ?? actions.stopFailure;
  const phase: 'setup' | 'loading' | 'running' | 'unloading' = unload
    ? 'unloading'
    : isRunning
      ? 'running'
      : isLoading
        ? 'loading'
        : 'setup';

  // The band previews what this run would add while it is being set up.
  useEffect(() => {
    if (!onPreviewChange) return undefined;
    if (phase === 'setup' && provider && estimate?.vram_bytes != null && estimate.ram_bytes != null) {
      onPreviewChange({ provider, modelName: model.name, vramBytes: estimate.vram_bytes, ramBytes: estimate.ram_bytes });
    } else {
      onPreviewChange(null);
    }
    return undefined;
  }, [estimate?.ram_bytes, estimate?.vram_bytes, model.name, onPreviewChange, phase, provider]);
  useEffect(() => () => onPreviewChange?.(null), [onPreviewChange]);

  // Focus the chosen engine when the panel opens.
  const focusedOnce = useRef(false);
  useEffect(() => {
    if (!focusedOnce.current && provider && variant === 'drawer') {
      focusedOnce.current = true;
      firstEngineRef.current?.focus();
    }
  }, [provider, variant]);

  const refresh = () =>
    Promise.all([runtimeProfiles.refreshRuntimeProfiles(), servingStatus.refreshServingStatus()]);
  const start = async () => {
    if (aliasError || contextRefusal || parallelRefusal) return;
    try {
      await actions.serveModel(buildServingConfig(selectedProfile, draft, controls));
    } finally {
      await refresh();
    }
  };
  const stop = async () => {
    try {
      await actions.unloadModel();
    } finally {
      await refresh();
    }
  };

  const trainedContext = options?.trained_context_tokens ?? null;
  const steps = contextSteps(trainedContext);
  const contextEntry = parseContextEntry(draft.contextSize);
  const contextValue = requestedContextTokens(contextEntry);
  // A refused entry always blocks Run. Its reason is shown at once, except
  // for a grouped count cut short ("1,048,") while the field has focus,
  // which every grouped entry passes through on the way to a valid count.
  const contextRefusal = controls.contextSize && contextEntry.kind === 'invalid' ? contextEntry : null;
  // The backend's plan for this run's parallel requests, when it offers one.
  const slotPlan = runOption?.parallel_requests ?? null;
  // Checked again against the runtime's most, which the plan carries.
  const parallelEntry = controls.parallelRequests ? parseParallelEntry(draft.parallelRequests, slotPlan?.maximum) : null;
  const parallelRefusal = parallelEntry?.kind === 'invalid' ? parallelEntry : null;
  const parallelNoteId = `par-note-${model.id}`;
  const parallelIssueId = `par-issue-${model.id}`;
  const contextError =
    contextRefusal && !(contextRefusal.incomplete && contextFocused) ? contextRefusal.reason : null;
  const contextSummary =
    contextValue !== null
      ? describeTokens(contextValue)
      : contextError
        ? (contextRefusal?.summary ?? 'Not accepted')
        : contextRefusal
          ? 'Incomplete'
          : 'Engine default';
  const contextOverTrained = exceedsTrainedContext(contextValue, trainedContext);
  const contextIssue = contextError ?? (contextOverTrained && trainedContext ? 'over-trained' : null);
  const sliderTokens =
    contextEntry.kind === 'invalid' ? requestedContextTokens(parseContextEntry(contextAnchor)) : contextValue;
  const sliderIndex = sliderTokens === null ? 0 : nearestStepPosition(steps, sliderTokens);
  // Choosing a stop requests exactly it. A controlled range reports no change
  // when the thumb already rests on the stop (a typed count between stops,
  // or an entry that is not a count), so a pointer release commits it too.
  const chooseContextStop = (position: number) => {
    const target = position === 0 ? null : (steps[position - 1] ?? null);
    if (contextEntry.kind === 'invalid' || contextValue !== target) {
      setContext(target === null ? '' : String(target));
    }
  };
  const ceiling = steps.at(-1) ?? 0;
  const scalePositions = contextScalePositions(steps.length, formatTokens(ceiling) === formatTokenCount(ceiling));
  const contextNoteId = `ctx-note-${model.id}`;
  const contextIssueId = `ctx-issue-${model.id}`;
  const memory = options?.memory;
  const fitOk = estimate?.fit === 'fits';
  const fixChoice =
    estimate && estimate.fit !== 'fits' && estimate.fit !== 'unknown'
      ? choices.find((choice) => choice.mode !== effectiveMode && placementEstimate(runOption, choice.mode)?.fit === 'fits')
      : undefined;
  const chooseCh = (choice: (typeof choices)[number]) => {
    if (choice.profileId) {
      setProfileId(choice.profileId);
    } else {
      update({ deviceMode: choice.mode });
    }
  };

  const sortedEngines = [...engines].sort(
    (a, b) => Number(Boolean(runOptionFor(b.provider)?.runnable)) - Number(Boolean(runOptionFor(a.provider)?.runnable))
  );
  const hue = hueStyle(provider);
  const titleId = `run-title-${model.id}`;
  const errorText = formatServeError(actions.serveError);

  const head = (
    <div className="dr-head" style={hue}>
      {onBack && (
        <Tooltip content="Back">
          <button type="button" className="act" aria-label="Back" onClick={onBack}>
            <ArrowLeft className="i" aria-hidden="true" />
          </button>
        </Tooltip>
      )}
      <div style={{ flex: 1, minWidth: 0 }}>
        <h2 id={titleId}>{model.name}</h2>
        <div className="sub">
          {[model.format?.toUpperCase(), model.quant, model.size ? formatGb(model.size) : null].filter(Boolean).join(' ')}
        </div>
      </div>
      <Tooltip content="Close (Esc)">
        <button type="button" className="act" aria-label="Close" onClick={onClose}>
          <X className="i" aria-hidden="true" />
        </button>
      </Tooltip>
    </div>
  );

  const messages = (
    <>
      {errorText && (
        <p className="message error" role="alert">
          <TriangleAlert className="i sm" aria-hidden="true" />
          {errorText}
        </p>
      )}
      {/* While running, the card above already names the preset serving it;
          an action's result, such as a failed stop, is still shown. */}
      {stopFailure && !errorText && phase === 'running' && (
        <p className="message warn" role="status">
          <TriangleAlert className="i sm" aria-hidden="true" />
          Could not stop {model.name}: {stopFailure}
        </p>
      )}
      {actions.message && !errorText && actions.message !== stopFailure && !(phase === 'running' && actions.messageSource === 'loaded') && (
        <p className="message" role="status">
          {actions.message}
        </p>
      )}
      {actions.isUnavailable && (
        <p className="message warn" role="status">
          The engine did not confirm the last request. Check its log on the engine page.
        </p>
      )}
    </>
  );

  if (phase !== 'setup' && engine && selectedProfile) {
    const endpoint = servedRow?.endpoint_url ?? engine.endpointUrl;
    // The preset serving this model, by its name, and the runtime version its
    // running instance launched from (the profile status reports it).
    const servingProfile =
      runtimeProfiles.profiles.find((profile) => profile.profile_id === served?.profile_id) ?? selectedProfile;
    const runtimeVersion = runtimeProfiles.statuses.find(
      (status) => status.profile_id === servingProfile.profile_id
    )?.runtime_version;
    return (
      <aside className={`drawer${variant === 'embedded' ? ' embedded' : ''}`} aria-labelledby={titleId}>
        {head}
        <div className="dr-body" style={hue}>
          <div className="done-card">
            <h3>
              {phase === 'running' ? (
                <CircleCheck className="i" aria-hidden="true" />
              ) : (
                <LoaderCircle className="i animate-spin" aria-hidden="true" />
              )}
              {phase === 'running'
                ? `Running on ${engine.name}`
                : unload
                  ? `Unloading from ${engine.name}`
                  : `Loading on ${engine.name}`}
            </h3>
            <div className="note" role="status">
              {phase === 'running'
                ? `Ready for requests${servedRow?.memory_bytes ? `, using ${formatGb(servedRow.memory_bytes)}` : ''}.`
                : unload
                  ? `${unloadText(unload)}. It takes no new requests.`
                : engine.state === 'running'
                  ? 'Reading weights into memory.'
                  : `Starting ${engine.name} first, then loading the model.`}
            </div>
            {phase === 'running' && (
              <p className="note" style={{ margin: '4px 0 0' }}>
                Preset {servingProfile.name}
                {runtimeVersion ? `, ${engine.name} ${runtimeVersion}` : ''}
              </p>
            )}
            {(phase === 'loading' || phase === 'unloading') && (
              <div className="loadbar" style={{ marginTop: 14 }} aria-hidden="true">
                <div />
              </div>
            )}
            {phase === 'running' && endpoint && (
              <>
                <div className="copyline">
                  <span className="mono">{endpoint}</span>
                  <Tooltip content="Copy address">
                    <button type="button" className="act" aria-label="Copy address" onClick={() => onCopy(endpoint, 'Address')}>
                      <Copy className="i sm" aria-hidden="true" />
                    </button>
                  </Tooltip>
                </div>
                <p className="note" style={{ marginTop: 8 }}>
                  Apps can also reach it through the Pumas API as{' '}
                  <span className="mono">{served?.model_alias ?? model.id}</span>.
                </p>
              </>
            )}
          </div>
          {messages}
          {phase === 'running' && served && (
            <TryPanel model={served.model_alias ?? model.id} profile={served.profile_id} />
          )}
        </div>
        <div className="dr-foot" style={hue}>
          {phase === 'running' ? (
            <>
              <button type="button" className="btn big primary" onClick={onClose}>
                <Check className="i" aria-hidden="true" />
                Done
              </button>
              <button type="button" className="btn" onClick={() => void stop()} disabled={actions.actionPhase === 'stopping'}>
                <Square className="i sm" aria-hidden="true" />
                {actions.actionPhase === 'stopping' ? 'Stopping' : 'Stop model'}
              </button>
              {failedUnload?.force_also_stops && failedUnload.force_also_stops.length > 0 && served && (
                <ForceStop
                  modelId={served.model_id}
                  profileId={served.profile_id}
                  modelName={model.name}
                  alsoStops={failedUnload.force_also_stops.map(nameOf)}
                />
              )}
            </>
          ) : unload ? (
            <>
              <button type="button" className="btn" onClick={onClose}>
                Close; unloading continues
              </button>
              {!unload.forced && (
                <ForceStop
                  modelId={model.id}
                  profileId={profileId}
                  modelName={model.name}
                  alsoStops={(unload.also_stops ?? []).map(nameOf)}
                />
              )}
            </>
          ) : (
            <>
              <button type="button" className="btn" onClick={onClose}>
                Close; loading continues
              </button>
              {load && <StopLoading load={load} modelName={model.name} />}
            </>
          )}
        </div>
      </aside>
    );
  }

  if (connecting) {
    return (
      <aside className={`drawer${variant === 'embedded' ? ' embedded' : ''}`} aria-labelledby={titleId}>
        {head}
        <div className="dr-body" style={hue}>
          <button ref={partsBackRef} type="button" className="btn quiet" onClick={() => setConnecting(false)}>
            <ArrowLeft className="i sm" aria-hidden="true" />
            Back to running it
          </button>
          <ModelPartsPanel
            modelId={model.id}
            provider={provider}
            profileId={selectedProfile?.profile_id}
            onChanged={() => void modelParts.read()}
          />
        </div>
      </aside>
    );
  }

  return (
    <aside className={`drawer${variant === 'embedded' ? ' embedded' : ''}`} aria-labelledby={titleId}>
      {head}
      <div className="dr-body" style={hue}>
        <fieldset className="step">
          <legend className="step-h">
            <StepNumber n={1} done={Boolean(provider && runOption?.runnable)} />
            Engine
          </legend>
          {runOptions.status === 'unavailable' && !options && (
            <p className="message warn" role="status">Could not read which engines can run this model: {runOptions.message}</p>
          )}
          {!options && runOptions.status === 'loading' && <p className="note">Checking which engines can run this model.</p>}
          <div className="engines">
            {sortedEngines.map((candidate) => {
              const verdict = runOptionFor(candidate.provider);
              const runnable = Boolean(verdict?.runnable);
              const selected = candidate.provider === provider;
              const pickable = runnable && candidate.state !== 'missing' && candidate.profiles.length > 0;
              const glyph = (
                <EngineGlyph
                  provider={candidate.provider}
                  iconSrc={candidate.iconSrc}
                  label={candidate.name}
                  state={candidate.state}
                  pip={candidate.pip}
                />
              );
              let line: string;
              let ok = false;
              if (!verdict) line = 'Checking';
              else if (!runnable) line = sentence(verdict.refusal?.message ?? 'Cannot run this model');
              else if (candidate.state === 'missing') line = 'Not installed';
              else if (candidate.profiles.length === 0) line = 'No preset yet';
              else if (candidate.state === 'running') {
                line = 'Running';
                ok = true;
              } else if (candidate.profiles.some((profile) => profileLaunchesOnServe(profile, candidate.descriptor))) {
                line = 'Stopped. Starts automatically.';
              } else line = 'Stopped. Start it on its page.';
              if (pickable) {
                return (
                  <label key={candidate.provider} className="etile" data-checked={selected} style={hueStyle(candidate.provider)}>
                    <input
                      ref={selected ? firstEngineRef : undefined}
                      type="radio"
                      className="sr"
                      name={`engine-${model.id}`}
                      checked={selected}
                      onChange={() => {
                        setProvider(candidate.provider);
                        setProfileId('');
                      }}
                    />
                    {glyph}
                    <span>
                      <span className="t1">{candidate.name}</span>
                      <span className={`t2${ok ? ' ok' : ''}`}>{line}</span>
                    </span>
                    <span className={`tick${selected ? '' : ' off'}`} aria-hidden="true">
                      {selected && <Check className="i xs" />}
                    </span>
                  </label>
                );
              }
              return (
                <div key={candidate.provider} className={`etile${runnable ? '' : ' off'}`} style={hueStyle(candidate.provider)}>
                  {glyph}
                  <span>
                    <span className="t1">{candidate.name}</span>
                    <span className="t2">{line}</span>
                  </span>
                  {runnable ? (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => onSetUpEngine(candidate.provider, candidate.state === 'missing' ? 'install' : 'preset')}
                    >
                      {candidate.state === 'missing' ? 'Install' : 'Set up'}
                    </button>
                  ) : (
                    <span />
                  )}
                </div>
              );
            })}
          </div>
        </fieldset>

        {engine && engineParts && runOption?.runnable && !partsNeeded && (
          <div className="parts-line">
            <Blocks className="i sm" aria-hidden="true" />
            <span>{engineParts.reason}</span>
            <button ref={partsOpenRef} type="button" className="btn" onClick={() => setConnecting(true)}>
              Parts
            </button>
          </div>
        )}

        {engine && selectedProfile && (
          <>
            <fieldset className="step">
              <legend className="step-h">
                <StepNumber n={2} done={fitOk} />
                Where it runs
              </legend>
              {choices.length > 0 && (
                <div className="seg-ctl">
                  {choices.map((choice) => {
                    const checked = choice.mode === effectiveMode;
                    return (
                      <Tooltip key={choice.mode} content={DEVICE_MODE_HINTS[choice.mode]}>
                        <label className="seg-option" data-checked={checked}>
                          <input
                            type="radio"
                            className="sr"
                            name={`where-${model.id}`}
                            checked={checked}
                            onChange={() => chooseCh(choice)}
                          />
                          {placementIcon(choice.mode)}
                          <span>{DEVICE_MODE_LABELS[choice.mode]}</span>
                        </label>
                      </Tooltip>
                    );
                  })}
                </div>
              )}
              {!controls.deviceMode && (
                <p className="note" style={{ margin: '8px 0 0' }}>
                  {engine.name} places models by preset; each choice uses the preset for it.
                </p>
              )}
              <div className="fit">
                {estimate && memory && (
                  <>
                    <FitRow
                      icon={<Gpu className="i sm" aria-hidden="true" />}
                      label="GPU"
                      addBytes={estimate.vram_bytes ?? 0}
                      freeBytes={memory.vram_free_bytes}
                      totalBytes={memory.vram_total_bytes}
                    />
                    <FitRow
                      icon={<MemoryStick className="i sm" aria-hidden="true" />}
                      label="RAM"
                      addBytes={estimate.ram_bytes ?? 0}
                      freeBytes={memory.ram_free_bytes}
                      totalBytes={memory.ram_total_bytes}
                    />
                  </>
                )}
                {estimate?.fit === 'fits' ? (
                  <div className="verdict ok" role="status">
                    <CircleCheck className="i sm" aria-hidden="true" />
                    <span>
                      {effectiveMode === 'cpu'
                        ? 'Fits in system memory. Slower than GPU.'
                        : effectiveMode === 'hybrid' || effectiveMode === 'auto'
                          ? 'Fits by sharing GPU and system memory.'
                          : 'Fits in GPU memory. Fastest option.'}{' '}
                      {estimate.context_bytes != null && slotPlan
                        ? `Includes ${formatGb(estimate.context_bytes)} of context for ${
                            slotPlan.slots === 1 ? 'one request' : `${slotPlan.slots} requests at once`
                          }.`
                        : 'Context memory comes on top.'}
                    </span>
                  </div>
                ) : estimate && estimate.fit !== 'unknown' ? (
                  <div className="verdict no" role="status">
                    <TriangleAlert className="i sm" aria-hidden="true" />
                    <span>
                      {estimate.fit === 'no_gpu'
                        ? 'No GPU memory is reported on this machine.'
                        : `Not enough ${estimate.fit === 'exceeds_gpu_memory' ? 'GPU' : 'system'} memory free.`}
                    </span>
                    {fixChoice && (
                      <button type="button" className="fix" onClick={() => chooseCh(fixChoice)}>
                        Use {DEVICE_MODE_LABELS[fixChoice.mode]}
                      </button>
                    )}
                  </div>
                ) : (
                  <div className="verdict unknown" role="status">
                    <CircleHelp className="i sm" aria-hidden="true" />
                    <span>
                      {options?.estimate.basis === 'unavailable'
                        ? 'The library has no size for this model, so the fit is not checked.'
                        : 'The memory sample is unavailable, so the fit is not checked.'}
                    </span>
                  </div>
                )}
              </div>
            </fieldset>

            {controls.contextSize && (
              <fieldset className="step">
                <legend className="step-h">
                  <StepNumber n={3} done={!contextRefusal} />
                  Context length
                  <span className="aside">{contextSummary}</span>
                </legend>
                <div className="ctx">
                  <div className="ctx-row">
                    <div className="ctx-track">
                      <input
                        type="range"
                        min={0}
                        max={steps.length}
                        step={1}
                        value={sliderIndex}
                        aria-label="Context length"
                        aria-valuetext={contextSummary}
                        aria-describedby={contextIssue ? `${contextIssueId} ${contextNoteId}` : contextNoteId}
                        onChange={(event) => chooseContextStop(Number(event.target.value))}
                        onPointerDown={(event) => {
                          sliderPressRef.current = event.button === 0;
                        }}
                        onPointerCancel={() => {
                          sliderPressRef.current = false;
                        }}
                        onPointerUp={(event) => {
                          if (sliderPressRef.current) {
                            chooseContextStop(Number(event.currentTarget.value));
                          }
                          sliderPressRef.current = false;
                        }}
                      />
                      <div className="ctx-scale" aria-hidden="true">
                        {scalePositions.map((position) => (
                          <span
                            key={position}
                            // Only the value the run will request is marked, not
                            // the stop a typed count is nearest to.
                            data-current={
                              position === 0
                                ? contextEntry.kind === 'default'
                                : steps[position - 1] === contextValue
                            }
                            data-edge={position === 0 ? 'start' : position === steps.length ? 'end' : undefined}
                            style={{ '--at': steps.length ? position / steps.length : 0 } as CSSProperties}
                          >
                            {position === 0 ? 'Default' : formatTokens(steps[position - 1] ?? 0)}
                          </span>
                        ))}
                      </div>
                    </div>
                    <input
                      className="input ctx-tokens"
                      inputMode="numeric"
                      autoComplete="off"
                      placeholder="Default"
                      aria-label="Context length in tokens"
                      aria-invalid={Boolean(contextError)}
                      aria-describedby={contextIssue ? `${contextIssueId} ${contextNoteId}` : contextNoteId}
                      ref={contextFieldRef}
                      value={draft.contextSize}
                      onChange={(event) => setContext(event.target.value)}
                      onFocus={() => setContextFocused(true)}
                      onBlur={() => setContextFocused(false)}
                    />
                  </div>
                  {/* Always present, so a reason that appears is announced. */}
                  <div id={contextIssueId} role="status">
                    {contextError ? (
                      <p className="ctx-issue err">
                        <TriangleAlert className="i sm" aria-hidden="true" />
                        {contextError}
                      </p>
                    ) : contextOverTrained && trainedContext ? (
                      <p className="ctx-issue warn">
                        <TriangleAlert className="i sm" aria-hidden="true" />
                        Longer than the {describeTokens(trainedContext)} this model was trained on.
                      </p>
                    ) : null}
                  </div>
                  <p className="note" id={contextNoteId} style={{ margin: '8px 0 0' }}>
                    How much text the model can keep in mind at once. More context uses more memory. Type an exact
                    count, or leave it empty for the engine default.
                    {trainedContext ? ` This model was trained on ${describeTokens(trainedContext)}.` : ''}
                  </p>
                </div>
              </fieldset>
            )}

            {slotPlan && (
              <fieldset className="step">
                <legend className="step-h">
                  <StepNumber n={controls.contextSize ? 4 : 3} done={!parallelRefusal} />
                  Requests at once
                  <span className="aside">{slotPlan.slots}</span>
                </legend>
                {controls.parallelRequests && (
                  <input
                    className="input ctx-tokens"
                    inputMode="numeric"
                    autoComplete="off"
                    placeholder={String(slotPlan.default_slots)}
                    aria-label="Requests at once"
                    aria-invalid={Boolean(parallelRefusal)}
                    aria-describedby={parallelRefusal ? `${parallelIssueId} ${parallelNoteId}` : parallelNoteId}
                    value={draft.parallelRequests}
                    onChange={(event) => update({ parallelRequests: event.target.value })}
                  />
                )}
                <div id={parallelIssueId} role="status">
                  {parallelRefusal && (
                    <p className="ctx-issue err">
                      <TriangleAlert className="i sm" aria-hidden="true" />
                      {parallelRefusal.reason}
                    </p>
                  )}
                </div>
                <p className="note" id={parallelNoteId} style={{ margin: '8px 0 0' }}>
                  {slotPlan.context_per_request != null
                    ? `Each request can use ${describeTokens(slotPlan.context_per_request)}. `
                    : slotPlan.context_sharing === 'shared'
                      ? 'The requests share the context. '
                      : ''}
                  {slotPlan.description}
                </p>
              </fieldset>
            )}

            <details className="adv">
              <summary>
                <span className="chev">
                  <ChevronRight className="i sm" aria-hidden="true" />
                </span>
                <SlidersHorizontal className="i sm" aria-hidden="true" />
                More settings
              </summary>
              <label className="field">
                <span>
                  Preset<small>Starting values for these settings</small>
                </span>
                <select className="input" value={profileId} onChange={(event) => setProfileId(event.target.value)}>
                  {providerProfiles.map((profile) => (
                    <option key={profile.profile_id} value={profile.profile_id}>
                      {profile.name}
                      {profileIsRunning(profile, runtimeProfiles.statuses) ? ' (running)' : ''}
                    </option>
                  ))}
                </select>
              </label>
              {controls.deviceId && (
                <label className="field">
                  <span>
                    GPU<small>Device identifier, such as cuda:0</small>
                  </span>
                  <input className="input" value={draft.deviceId} onChange={(event) => update({ deviceId: event.target.value })} />
                </label>
              )}
              {controls.gpuLayers && (
                <label className="field">
                  <span>
                    Layers on GPU<small>Empty for all; fewer shares with system memory</small>
                  </span>
                  <input
                    className="input"
                    inputMode="numeric"
                    value={draft.gpuLayers}
                    onChange={(event) => update({ gpuLayers: event.target.value })}
                  />
                </label>
              )}
              {controls.tensorSplit && (
                <label className="field">
                  <span>
                    Split across GPUs<small>Comma-separated shares, such as 1,1</small>
                  </span>
                  <input className="input" value={draft.tensorSplit} onChange={(event) => update({ tensorSplit: event.target.value })} />
                </label>
              )}
              <div className="field">
                <span id={`keep-${model.id}`}>
                  Keep loaded<small>Stay in memory when idle</small>
                </span>
                <button
                  type="button"
                  className="switch"
                  role="switch"
                  aria-checked={draft.keepLoaded}
                  aria-labelledby={`keep-${model.id}`}
                  onClick={() => update({ keepLoaded: !draft.keepLoaded })}
                />
              </div>
              <label className="field">
                <span>
                  Name for apps<small>{aliasRequired ? 'Required: another engine serves this model' : 'Optional alias in the Pumas API'}</small>
                </span>
                <input
                  className="input"
                  placeholder={model.id}
                  value={draft.modelAlias}
                  aria-invalid={Boolean(aliasError)}
                  onChange={(event) => update({ modelAlias: event.target.value })}
                />
                {aliasError && <span className="err">{aliasError}</span>}
              </label>
              <div className="field">
                <span />
                <button type="button" className="btn quiet" onClick={() => onOpenEngine(engine.provider)}>
                  Edit presets
                </button>
              </div>
            </details>
            {messages}
          </>
        )}
      </div>
      <div className="dr-foot" style={hue}>
        {partsNeeded && !blockReason && (
          <>
            <button
              ref={partsOpenRef}
              type="button"
              className="btn big primary"
              onClick={() => setConnecting(true)}
            >
              <Blocks className="i" aria-hidden="true" />
              Connect parts
            </button>
            <span className="note">{engineParts.reason}</span>
          </>
        )}
        <button
          type="button"
          className={`btn big${partsNeeded ? '' : ' primary'}`}
          onClick={() => void start()}
          disabled={
            Boolean(blockReason) ||
            partsNeeded ||
            Boolean(aliasError) ||
            Boolean(contextRefusal) ||
            Boolean(parallelRefusal) ||
            startBlocked ||
            !engine
          }
        >
          <Play className="i" aria-hidden="true" />
          {engine ? `Run on ${engine.name}` : 'Run'}
        </button>
        {blockReason ? (
          <span className="note">{blockReason}</span>
        ) : partsNeeded ? (
          <span className="sr">Connect this model’s parts first.</span>
        ) : servingUnobservable ? (
          <span className="note">Serving status unavailable. Wait for it to be confirmed before running again.</span>
        ) : (
          engine &&
          selectedProfile &&
          !profileIsRunning(selectedProfile, runtimeProfiles.statuses) && (
            <span className="note">{engine.name} will start first.</span>
          )
        )}
      </div>
    </aside>
  );
}
