import { useState } from 'react';
import { Activity, Bookmark, CircleArrowUp, Info, MessagesSquare, Power, Share2, Sigma, Square } from 'lucide-react';
import type { ConnectorDescriptor, ConnectorStatus } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import { useConnectors, type ConnectorCommand } from '../../../hooks/useConnectors';
import { ExternalLink } from '../../ui/ExternalLink';
import { Tooltip } from '../../ui';
import { EngineGlyph, hueStyle, type EnginePip, type EngineState } from '../EngineGlyph';
import { Fact } from '../Fact';
import { NotInstalled } from '../NotInstalled';
import { PageHead } from '../PageHead';
import { ProgressTrack } from '../ProgressTrack';
import { themedImageSrc } from '../engines';
import type { ResolvedTheme } from '../useThemePreference';
import { ConnectorEnrolment, ConnectorNotice } from './ConnectorSetup';
import { ConnectorPolicy } from './ConnectorPolicy';
import { buildProgress, connectorStateText, formatCount, formatTime, stageText, usageLines, callTotal } from './connectorText';

type Run = (command: ConnectorCommand) => Promise<boolean>;

interface SharingPageProps {
  libraryModels: readonly ModelInfo[];
  theme: ResolvedTheme;
}

/**
 * Sharing: one page per connector plugin (ADR 0017 s6), laid out as an engine
 * page. A projection of the backend's descriptors and live status; every
 * refusal shows the backend's reason.
 */
export function SharingPage({ libraryModels, theme }: SharingPageProps) {
  const { descriptors, statuses, loadError, refusals, busy, run } = useConnectors();
  return (
    <div className="view" data-testid="sharing-view">
      {loadError && <p className="message error" role="alert">{loadError}</p>}
      {descriptors === null ? (
        <p className="note" role="status">Loading…</p>
      ) : descriptors.length === 0 ? (
        <p className="note">No connector plugins are registered.</p>
      ) : (
        descriptors.map((descriptor) => (
          <ConnectorPage
            key={descriptor.id}
            descriptor={descriptor}
            status={statuses.get(descriptor.id) ?? null}
            refusal={refusals.get(descriptor.id) ?? null}
            busy={busy.has(descriptor.id)}
            run={(command) => run(descriptor.id, command)}
            libraryModels={libraryModels}
            theme={theme}
          />
        ))
      )}
    </div>
  );
}

interface PageProps {
  descriptor: ConnectorDescriptor;
  status: ConnectorStatus | null;
  refusal: string | null;
  busy: boolean;
  run: Run;
  libraryModels: readonly ModelInfo[];
  theme: ResolvedTheme;
}

/** The ring the glyph draws for the connector's state, as an engine's does. */
function glyphState(status: ConnectorStatus | null): { state: EngineState; pip: EnginePip } {
  switch (status?.state.state) {
    case 'online':
      return { state: 'running', pip: status.in_flight > 0 ? 'busy' : 'none' };
    case 'starting':
    case 'awaiting_confirmation':
    case 'reconnecting':
    case 'stopping':
      return { state: 'starting', pip: 'none' };
    case 'failed':
      return { state: 'error', pip: 'error' };
    default:
      return { state: 'stopped', pip: 'none' };
  }
}

/** The connector's mark, credited where the manifest gives a credit. */
function ConnectorGlyph({ descriptor, theme, state, pip }: {
  descriptor: ConnectorDescriptor;
  theme: ResolvedTheme;
  state: EngineState;
  pip?: EnginePip;
}) {
  const glyph = (
    <EngineGlyph
      provider={descriptor.id}
      iconSrc={themedImageSrc(descriptor.image, descriptor.image_dark, theme)}
      label={descriptor.display_name}
      state={state}
      pip={pip ?? 'none'}
    />
  );
  if (!descriptor.image_credit) return glyph;
  return (
    <Tooltip content={descriptor.image_credit}>
      <span role="img" aria-label={descriptor.image_credit} data-testid="connector-mark">
        {glyph}
      </span>
    </Tooltip>
  );
}

/** Licence and source, one quiet line. */
function MetaRow({ descriptor }: { descriptor: ConnectorDescriptor }) {
  return (
    <p className="meta-row" data-testid="connector-meta">
      <span>{descriptor.license.spdx}</span>
      <ExternalLink href={descriptor.license.source}>Source</ExternalLink>
    </p>
  );
}

function ConnectorPage({ descriptor, status, refusal, busy, run, libraryModels, theme }: PageProps) {
  const install = status?.install ?? { state: 'not_installed' as const };
  // A build that runs while an update builds or after an update fails still counts.
  const installedCommit =
    install.state === 'installed' ? install.commit : install.state === 'not_installed' ? null : install.installed_commit ?? null;
  const hue = hueStyle(descriptor.id);

  if (!installedCommit) {
    return (
      <article data-testid={`connector-${descriptor.id}`} aria-label={descriptor.display_name} style={hue}>
        <NotInstalled
          glyph={<ConnectorGlyph descriptor={descriptor} theme={theme} state="missing" />}
          name={descriptor.display_name}
          description={descriptor.description}
        >
          <ConnectorInstallAction descriptor={descriptor} status={status} busy={busy} run={run} />
          {refusal && <p className="message error" role="alert" data-testid="connector-refusal">{refusal}</p>}
          <MetaRow descriptor={descriptor} />
        </NotInstalled>
      </article>
    );
  }

  return (
    <InstalledPage
      descriptor={descriptor}
      status={status}
      refusal={refusal}
      busy={busy}
      run={run}
      libraryModels={libraryModels}
      theme={theme}
    />
  );
}

/** Install, the build's progress, or the failed stage with its reason. */
function ConnectorInstallAction({ descriptor, status, busy, run }: Omit<PageProps, 'refusal' | 'libraryModels' | 'theme'>) {
  const install = status?.install ?? { state: 'not_installed' as const };
  if (install.state === 'installing') {
    const progress = buildProgress(install);
    return (
      <div className="install-progress" data-testid="connector-install-progress">
        <ProgressTrack label={`${descriptor.display_name} build`} {...progress} />
      </div>
    );
  }
  return (
    <>
      {!descriptor.host.qualified && (
        <p className="message warn" role="status" data-testid="connector-host-reason">
          {descriptor.host.reason ?? 'This machine is not supported.'}
        </p>
      )}
      {install.state === 'failed' && (
        <p className="message error" role="alert" data-testid="connector-install-failed">
          {stageText(install.stage)} failed: {install.reason}
        </p>
      )}
      <Tooltip content="Builds it from source on this machine">
        <button
          type="button"
          className="btn primary"
          data-testid="connector-install"
          disabled={busy}
          onClick={() => void run((api) => api.install_connector(descriptor.id))}
        >
          {install.state === 'failed' ? 'Try again' : 'Install'}
        </button>
      </Tooltip>
    </>
  );
}

function InstalledPage({ descriptor, status, refusal, busy, run, libraryModels, theme }: PageProps) {
  const id = descriptor.id;
  const state = status ? connectorStateText(status.state) : null;
  const policy = status?.policy ?? null;
  const stopping = status?.state.state === 'stopping' ? status.state : null;
  const missing = status?.state.state === 'off' ? status.state.missing : [];
  const ring = glyphState(status);
  // What is missing and the confirmation code show below the header, so the line stays short.
  const detail = status?.state.state === 'off' || status?.state.state === 'awaiting_confirmation' ? null : state?.detail;

  return (
    <article data-testid={`connector-${id}`} aria-label={descriptor.display_name} style={hueStyle(id)}>
      <PageHead
        glyph={<ConnectorGlyph descriptor={descriptor} theme={theme} state={ring.state} pip={ring.pip} />}
        title={descriptor.display_name}
        on={status?.state.state === 'online'}
        statusTestId="connector-state"
        status={
          <>
            {state ? state.title : 'Not running'}
            {detail && <span className="note" data-testid="connector-state-reason">· {detail}</span>}
          </>
        }
        actions={policy && <SharingActions id={id} sharing={policy.sharing} stopping={Boolean(stopping)} busy={busy} run={run} />}
      />
      <MetaRow descriptor={descriptor} />
      <div className="page-notes">
        {refusal && <p className="message error" role="alert" data-testid="connector-refusal">{refusal}</p>}
        {stopping && (
          <p className="message" role="status" data-testid="connector-draining">
            Finishing calls{stopping.waiting_on.length ? `: waiting on ${stopping.waiting_on.join(', ')}` : ''}
          </p>
        )}
        {status?.last_error && (
          <p className="message error" data-testid="connector-last-error">
            <span>{status.last_error.message}</span>
            {status.last_error.code && (
              <span className="mono note" data-testid="connector-last-error-code">{status.last_error.code}</span>
            )}
            <span className="note">{formatTime(status.last_error.time)}</span>
          </p>
        )}
        {status?.shared_models_reason && (
          <p className="message warn" role="status" data-testid="connector-shared-models-reason">{status.shared_models_reason}</p>
        )}
        {missing.length > 0 && (
          <ul className="blockers" aria-label="Before sharing starts" data-testid="connector-missing">
            {missing.map((blocker) => <li key={blocker.code}>{blocker.reason}</li>)}
          </ul>
        )}
      </div>
      {status && <LiveFacts descriptor={descriptor} status={status} busy={busy} run={run} />}
      {policy && (
        <>
          {!policy.notice_current && <ConnectorNotice descriptor={descriptor} busy={busy} run={run} />}
          <ConnectorEnrolment descriptor={descriptor} status={status} busy={busy} run={run} />
          <ConnectorPolicy descriptor={descriptor} policy={policy} libraryModels={libraryModels} busy={busy} run={run} />
        </>
      )}
    </article>
  );
}

function SharingActions({ id, sharing, stopping, busy, run }: {
  id: string;
  sharing: boolean;
  stopping: boolean;
  busy: boolean;
  run: Run;
}) {
  // Another change does not hold these up: a click that is lost goes on
  // costing the owner money.
  const [asked, setAsked] = useState<'now' | 'drain' | null>(null);
  const stop = (how: 'now' | 'drain') => {
    setAsked(how);
    void run((api) => api.set_connector_sharing(id, false, how === 'now')).then(() => (
      setAsked((current) => (current === how ? null : current))
    ));
  };
  if (!sharing) {
    return (
      <button
        type="button"
        className="btn primary"
        data-testid="connector-start"
        disabled={busy}
        onClick={() => void run((api) => api.set_connector_sharing(id, true, false))}
      >
        <Power className="i sm" aria-hidden="true" />
        Start sharing
      </button>
    );
  }
  return (
    <>
      <Tooltip content="Ends calls in progress">
        <button
          type="button"
          className="btn quiet"
          data-testid="connector-stop-now"
          disabled={asked === 'now'}
          onClick={() => stop('now')}
        >
          Stop now
        </button>
      </Tooltip>
      <Tooltip content="Lets calls in progress finish first">
        <button
          type="button"
          className="btn"
          data-testid="connector-stop"
          disabled={stopping || asked !== null}
          onClick={() => stop('drain')}
        >
          <Square className="i sm" aria-hidden="true" />
          Stop sharing
        </button>
      </Tooltip>
    </>
  );
}

/** A focusable info mark whose tooltip holds a fact's detail, for pointer, keyboard and screen reader users alike. */
function DetailsTip({ label, content, testId }: { label: string; content: string; testId: string }) {
  return (
    <Tooltip content={content} wraps>
      <button type="button" className="act" style={{ width: 24, height: 24 }} aria-label={label} data-testid={testId}>
        <Info className="i xs" aria-hidden="true" />
      </button>
    </Tooltip>
  );
}

/** The facts strip: the build, the shared models and the calls, live. */
function LiveFacts({ descriptor, status, busy, run }: {
  descriptor: ConnectorDescriptor;
  status: ConnectorStatus;
  busy: boolean;
  run: Run;
}) {
  const install = status.install;
  const shared = [
    ...status.policy.served_models.flatMap((model) => (model.shared_as ? [model.shared_as] : [])),
    ...(status.policy.picked_cloud_models ?? []).filter((model) => model.offered).map((model) => model.alias),
  ];
  const provenance =
    install.state === 'installed'
      ? (install.source === 'release'
          ? [
              `Release ${install.git_ref} of ${install.repo}`,
              `Commit ${install.commit}`,
              `Installed ${formatTime(install.built_at)}`,
              `SHA-256 ${install.sha256}`,
            ]
          : [
              `${install.source === 'development' ? 'Development build' : install.source} of ${install.repo}`,
              `Commit ${install.commit} on ${install.git_ref}`,
              `Built ${formatTime(install.built_at)} with Go ${install.go_version}`,
              `SHA-256 ${install.sha256}`,
            ]
        ).join('. ')
      : null;
  const commit = install.state === 'installed' ? install.commit : install.state === 'not_installed' ? null : install.installed_commit ?? null;
  const calls = callTotal(status.session);

  return (
    <>
      {install.state === 'failed' && (
        <div className="page-notes">
          <p className="message error" role="alert" data-testid="connector-install-failed">
            Update failed at {stageText(install.stage).toLowerCase()}: {install.reason}
          </p>
        </div>
      )}
      <dl className="facts" data-testid="connector-status">
        <Fact icon={<Bookmark className="i xs" aria-hidden="true" />} label="Version" testId="connector-version">
          <span className="mono commit">{commit?.slice(0, 7)}</span>
          {install.state === 'installed' && <span className="note">{install.git_ref}</span>}
          {provenance && <DetailsTip label="Build details" content={provenance} testId="connector-provenance" />}
          {install.state === 'installing' ? (
            <ProgressTrack label={`${descriptor.display_name} update`} {...buildProgress(install)} />
          ) : (
            <Tooltip content="Builds the newest commit; keeps this build if nothing changed">
              <button
                type="button"
                className="btn quiet"
                style={{ height: 24, padding: '0 6px', color: 'var(--hue)' }}
                data-testid="connector-update"
                disabled={busy}
                onClick={() => void run((api) => api.install_connector(descriptor.id))}
              >
                <CircleArrowUp className="i xs" aria-hidden="true" />
                Update
              </button>
            </Tooltip>
          )}
        </Fact>
        <Fact icon={<Share2 className="i xs" aria-hidden="true" />} label="Shared now" testId="connector-shared-served">
          {shared.join(', ') || <span className="note">None</span>}
        </Fact>
        <Fact icon={<Activity className="i xs" aria-hidden="true" />} label="In flight" testId="connector-in-flight">
          {status.in_flight}
        </Fact>
        <Fact
          icon={<MessagesSquare className="i xs" aria-hidden="true" />}
          label="Calls this session"
          testId="connector-session"
        >
          {formatCount(calls)}
          <span className="note">
            {formatCount(status.session.tokens_in)} in / {formatCount(status.session.tokens_out)} out tokens
          </span>
          {calls > 0 && (
            <DetailsTip label="Call details" content={usageLines(status.session).join('. ')} testId="connector-call-details" />
          )}
        </Fact>
        {/* The backend's totals include the running session. */}
        <Fact
          icon={<Sigma className="i xs" aria-hidden="true" />}
          label="Calls since enrolment"
          testId="connector-totals"
        >
          {formatCount(callTotal(status.totals))}
          <span className="note">
            {formatCount(status.totals.tokens_in)} in / {formatCount(status.totals.tokens_out)} out tokens
          </span>
          {callTotal(status.totals) > 0 && (
            <DetailsTip label="Call details since enrolment" content={usageLines(status.totals).join('. ')} testId="connector-totals-details" />
          )}
        </Fact>
      </dl>
    </>
  );
}
