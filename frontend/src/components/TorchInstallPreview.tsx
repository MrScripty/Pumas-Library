import { useEffect, useRef, useState } from 'react';
import { ArrowLeft, ChevronRight, CircleCheck, ExternalLink, Loader2, TriangleAlert } from 'lucide-react';
import type { TorchRuntimeAutomaticBuilds, TorchRuntimeHostDriverState } from '@pumas/desktop-contract';
import { api } from '../api/adapter';
import type { TorchRuntimeOptions, TorchRuntimePreviewOutcome, TorchRuntimePreviewRejectReason, TorchVerifiedRuntime } from '../types/torch-install';

/** A ready automatic selection, held until the user confirms the plan. */
interface AutomaticPlan {
  previewId: string;
  automatic: TorchRuntimeAutomaticBuilds;
  /** When the backend's selection token stops being accepted (ms since epoch). */
  expiresAt: number;
}

function driverStateLabel(state: TorchRuntimeHostDriverState): string {
  switch (state) {
    case 'missing': return 'No NVIDIA driver is installed';
    case 'too_old': return 'The NVIDIA driver is too old';
    case 'unreported': return 'The NVIDIA driver did not report its CUDA version';
  }
}

function DriverDownload({ url }: { url: string }) {
  return (
    <button type="button" className="btn" onClick={() => void api.open_url(url)}>
      <ExternalLink className="i sm" aria-hidden="true" />
      NVIDIA driver download
    </button>
  );
}

/**
 * The builds an automatic install will try, newest first, as the backend
 * planned them for this computer, and why it is CPU-only when it is.
 */
function AutomaticPlanView({ automatic }: { automatic: TorchRuntimeAutomaticBuilds }) {
  return (
    <section className="panel torch-plan" role="group" aria-label="Automatic build plan">
      <div className="sec-h">
        <h2>Automatic build plan</h2>
        <p>Tried in order; the first build that installs is kept.</p>
      </div>
      <ol className="plan-builds" aria-label="Builds to try">
        {automatic.candidates.map((candidate, index) => (
          <li key={candidate}>
            <span className="num" aria-hidden="true">{index + 1}</span>
            <span className="mono">{candidate}</span>
          </li>
        ))}
      </ol>
      {automatic.cpuOnlyReason ? (
        <div className="message warn" role="note">
          <TriangleAlert className="i sm" aria-hidden="true" />
          <div className="plan-why">
            {automatic.driverState && <b>{driverStateLabel(automatic.driverState)}.</b>}
            <span>{automatic.cpuOnlyReason}</span>
            {automatic.downloadUrl && <DriverDownload url={automatic.downloadUrl} />}
          </div>
        </div>
      ) : automatic.driverCuda ? (
        <p className="verdict ok">
          <CircleCheck className="i sm" aria-hidden="true" />
          The installed NVIDIA driver supports CUDA {automatic.driverCuda}.
        </p>
      ) : null}
    </section>
  );
}

interface TorchInstallPreviewProps {
  tag: string;
  onBack: () => void;
  onInstall: (previewId: string) => void;
}

function reasonLabel(reason: TorchRuntimePreviewRejectReason): string {
  switch (reason) {
    case 'unsupported': return 'Unsupported selection';
    case 'validation_failed': return 'Selection failed validation';
    case 'network_inconclusive': return 'Network inconclusive';
    case 'inconclusive': return 'Selection inconclusive';
    case 'host_driver': return 'GPU driver required';
  }
}

/** Display text for an identifier the backend sends, such as `nunchaku`. */
function displayName(id: string): string {
  return id.replaceAll('_', ' ').replace(/^\w/, (first) => first.toUpperCase());
}

function extrasLabel(extras: readonly string[]): string {
  return extras.length === 0 ? 'general' : extras.map(displayName).join(' + ');
}

function sameExtras(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((extra) => right.includes(extra));
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function TorchInstallPreview({ tag, onBack, onInstall }: TorchInstallPreviewProps) {
  const [runtimeOptions, setRuntimeOptions] = useState<TorchRuntimeOptions | null>(null);
  const [loadingOptions, setLoadingOptions] = useState(true);
  const [buildChoice, setBuildChoice] = useState('auto');
  const [extraChoices, setExtraChoices] = useState<string[]>([]);
  const [pythonChoice, setPythonChoice] = useState('auto');
  const [useVerifiedVersions, setUseVerifiedVersions] = useState(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [driverDownloadUrl, setDriverDownloadUrl] = useState<string | null>(null);
  const [plan, setPlan] = useState<AutomaticPlan | null>(null);
  const [attempt, setAttempt] = useState(0);
  const requestNumber = useRef(0);

  useEffect(() => {
    let active = true;
    requestNumber.current += 1;
    setRuntimeOptions(null);
    setLoadingOptions(true);
    setStarting(false);
    setPythonChoice('auto');
    setBuildChoice('auto');
    setExtraChoices([]);
    setUseVerifiedVersions(false);
    setError(null);
    setDriverDownloadUrl(null);
    setPlan(null);

    void api.get_torch_runtime_options().then((options) => {
      if (active) {
        setRuntimeOptions(options);
        setBuildChoice(options.defaultBuild);
      }
    }).catch((cause: unknown) => {
      if (active) setError(`Torch runtime choices unavailable: ${errorText(cause)}`);
    }).finally(() => {
      if (active) setLoadingOptions(false);
    });

    return () => {
      active = false;
      requestNumber.current += 1;
    };
  }, [tag, attempt]);

  // Requirements name the extra whose own wheel allows one selection.
  const requirementOf = (extra: string) => runtimeOptions?.adapterRequirements.find((requirement) => requirement.adapter === extra);
  // An extra whose own wheel allows one selection is offered only for its release.
  const offered = (extra: string) => runtimeOptions?.extras.includes(extra) === true
    && (requirementOf(extra)?.tag ?? tag) === tag;
  const offeredExtras = (runtimeOptions?.extras ?? []).filter(offered);
  const toggleExtra = (extra: string, selected: boolean) => {
    const requirement = requirementOf(extra);
    if (selected && requirement) {
      setBuildChoice(requirement.build);
      setPythonChoice(requirement.python);
    }
    setExtraChoices((current) => selected ? [...current.filter((item) => item !== extra), extra] : current.filter((item) => item !== extra));
    setError(null);
  };
  const extraRequirements = extraChoices.flatMap((extra) => requirementOf(extra) ?? []);
  const verifiedChoices: TorchVerifiedRuntime[] = (runtimeOptions?.verified ?? [])
    .filter((record) => record.tag === tag && runtimeOptions?.builds.includes(record.build) && record.extras.every(offered));
  const selectedVerified = verifiedChoices.find((record) => record.build === buildChoice && record.python === pythonChoice && sameExtras(record.extras, extraChoices));

  const startInstallation = async () => {
    if (!runtimeOptions || starting || !extraChoices.every(offered)) return;
    const currentRequest = ++requestNumber.current;
    const build = buildChoice;
    const python = pythonChoice;
    const extras = [...extraChoices];
    // Pinning applies only to an exact verified selection; Rust refuses others.
    const pinVerified = useVerifiedVersions && selectedVerified !== undefined;
    setStarting(true);
    setError(null);
    setDriverDownloadUrl(null);
    setPlan(null);

    try {
      const outcome: TorchRuntimePreviewOutcome = await api.preview_torch_runtime({
        tag,
        build,
        python,
        extras,
        ...(pinVerified ? { verified_versions: true } : {}),
      });
      if (requestNumber.current !== currentRequest) return;
      if (outcome.status === 'rejected') {
        setError(`${reasonLabel(outcome.reason)}: ${outcome.message}`);
        setDriverDownloadUrl(outcome.hostDriver?.downloadUrl ?? null);
        setStarting(false);
        return;
      }
      const selection = outcome.preview;
      if (!selection.previewId || selection.expiresInSeconds <= 0 || selection.tag !== tag
        || selection.build !== build || selection.python !== python || !sameExtras(selection.extras, extras)) {
        setError('Torch selection could not be confirmed. Try again.');
        setStarting(false);
        return;
      }
      // An automatic selection shows its plan first; the user confirms it.
      if (selection.automatic) {
        setPlan({
          previewId: selection.previewId,
          automatic: selection.automatic,
          expiresAt: Date.now() + selection.expiresInSeconds * 1000,
        });
        setStarting(false);
        return;
      }
      onInstall(selection.previewId);
    } catch (cause) {
      if (requestNumber.current === currentRequest) {
        setError(`Could not start Torch installation: ${errorText(cause)}`);
        setStarting(false);
      }
    }
  };

  // A plan answers one selection; any change of choice asks again.
  useEffect(() => {
    setPlan(null);
  }, [buildChoice, pythonChoice, extraChoices, useVerifiedVersions]);

  const confirmPlan = () => {
    if (!plan) return;
    if (Date.now() >= plan.expiresAt) {
      // The selection token expired; plan again instead of sending a stale one.
      void startInstallation();
      return;
    }
    onInstall(plan.previewId);
  };

  return (
    <section className="torch-install" aria-label={`Torch installation preview for ${tag}`}>
      <div className="torch-install-body">
        <button type="button" className="btn quiet torch-back" onClick={onBack}>
          <ArrowLeft className="i sm" aria-hidden="true" /> All versions
        </button>
        <div className="torch-install-head">
          <h3>Install Torch {tag}</h3>
          <p className="note">
            Pumas chooses the build and a private Python version for this computer.{' '}
            {runtimeOptions && runtimeOptions.modalities.length > 0 && <>Every install includes {runtimeOptions.modalities.join(', ')} support at their current releases.</>}
          </p>
          <p className="note">
            Package and Python resolution, wheel downloads, and installation happen within the install task after you confirm below. Installation does not select or start this version. This flow uses official binary wheels only; device use and startup are checked when the version first runs.
          </p>
        </div>
        {runtimeOptions && offeredExtras.length > 0 && (
          <fieldset className="torch-options" disabled={starting}>
            <legend className="torch-legend">Optional extras</legend>
            <div className="filters">
              {offeredExtras.map((extra) => (
                <label key={extra} className="chip" data-checked={extraChoices.includes(extra)}>
                  <input type="checkbox" name="torch-extra" value={extra} checked={extraChoices.includes(extra)} onChange={(event) => toggleExtra(extra, event.target.checked)} />
                  {displayName(extra)}
                </label>
              ))}
            </div>
            {extraRequirements.map((requirement) => <p key={requirement.adapter} className="note">
              {displayName(requirement.adapter)} installs only with the {requirement.build} build and Python {requirement.python.replace(/^python/, '')}, which its wheel was built for.
            </p>)}
          </fieldset>
        )}
        {loadingOptions && <p role="status" className="note torch-status"><Loader2 aria-hidden="true" className="i sm animate-spin" />Loading Torch choices…</p>}
        {runtimeOptions && <>
          {verifiedChoices.length > 0 && <div role="group" aria-label="Verified combinations" className="panel torch-verified">
            <div className="sec-h">
              <h2>Verified combinations</h2>
              <p>Builds tested as working with this release.</p>
            </div>
            <div className="filters">
              {verifiedChoices.map((record) => (
                <button key={`${record.build}-${record.python}-${extrasLabel(record.extras)}`} type="button" className="chip" disabled={starting} aria-pressed={selectedVerified === record} onClick={() => { setBuildChoice(record.build); setPythonChoice(record.python); setExtraChoices([...record.extras]); setError(null); }}>
                  {record.build} · {record.python} · {extrasLabel(record.extras)}
                </button>
              ))}
            </div>
            {selectedVerified && <p className="note">
              Tested as working on {selectedVerified.verifiedOn} with {selectedVerified.packages.map((item) => `${item.name} ${item.version}`).join(', ')}. {selectedVerified.scope} {useVerifiedVersions
                ? 'Installing uses exactly these package versions, so the installed runtime matches the record.'
                : 'Installing resolves current package versions, which may be newer; this record is shown as evidence for the installed runtime only when its installed versions match it.'}
            </p>}
            {selectedVerified && <label className="torch-check">
              <input type="checkbox" disabled={starting} checked={useVerifiedVersions} onChange={(event) => { setUseVerifiedVersions(event.target.checked); setError(null); }} />
              Install the verified package versions
            </label>}
          </div>}
          <details className="adv">
            <summary>
              <span className="chev">
                <ChevronRight className="i sm" aria-hidden="true" />
              </span>
              Advanced setup
            </summary>
            <label className="field">
              <span>
                Build<small>Platform-supported builds of this release</small>
              </span>
              <select aria-label="Torch build" className="input" disabled={starting} value={buildChoice} onChange={(event) => { setBuildChoice(event.target.value); setError(null); }}>
                <option value="auto">Select automatically</option>
                {runtimeOptions.builds.filter((build) => build !== 'auto').map((build) => <option key={build} value={build}>{build}</option>)}
              </select>
            </label>
            {pythonChoice !== 'auto' && <div className="field">
              <span>Python {pythonChoice.replace(/^python/, '')}</span>
              <button type="button" className="btn quiet" disabled={starting} onClick={() => { setPythonChoice('auto'); setError(null); }}>Select automatically</button>
            </div>}
            <p className="note" style={{ margin: '10px 0 0' }}>Release and package compatibility are checked during installation; a modality whose packages cannot install here is left out and reported with its reason.</p>
          </details>
        </>}
        {starting && <p role="status" className="note torch-status"><Loader2 aria-hidden="true" className="i sm animate-spin" />Starting installation…</p>}
        {plan && <AutomaticPlanView automatic={plan.automatic} />}
        {error && <div role="alert" className="message error">
          <TriangleAlert className="i sm" aria-hidden="true" />
          <div className="plan-why">
            <span>{error}</span>
            {driverDownloadUrl && <DriverDownload url={driverDownloadUrl} />}
          </div>
        </div>}
        {error && !runtimeOptions && !loadingOptions && <button type="button" className="btn" onClick={() => setAttempt((value) => value + 1)}>Retry Torch choices</button>}
      </div>
      <div className="dr-foot torch-install-foot">
        <button type="button" className="btn big primary" aria-describedby="torch-install-hint" disabled={!runtimeOptions || starting} onClick={() => (plan ? confirmPlan() : void startInstallation())}>
          {starting ? 'Starting installation…' : plan ? 'Install with this plan' : 'Install Torch'}
        </button>
        <span id="torch-install-hint" className="note">
          {loadingOptions ? 'Loading local Torch choices.' : starting ? 'Starting the install task.' : plan ? 'Review the builds above, then confirm to start installation.' : 'Confirm to start package resolution and installation.'}
        </span>
      </div>
    </section>
  );
}
