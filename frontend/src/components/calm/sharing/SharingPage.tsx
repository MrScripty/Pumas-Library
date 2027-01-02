import { useState, type ReactNode } from 'react';
import { Activity, Bookmark, CircleArrowUp, Info, MessagesSquare, Power, RefreshCw, Share2, Sigma, Square, Undo2 } from 'lucide-react';
import type { ConnectorBuild, ConnectorDescriptor, ConnectorInstall, ConnectorInstallOption, ConnectorStatus } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import { useConnectors, type ConnectorCommand } from '../../../hooks/useConnectors';
import { useConnectorOffer, type ConnectorOfferState } from '../../../hooks/useConnectorOffer';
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
import { ConnectorOptions, SharedOffer } from './ConnectorPolicy';
import { buildProgress, connectorStateText, formatCount, formatTime, installOptionText, stageText, usageLines, callTotal } from './connectorText';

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

/** Licence, source and the network's own pages, one quiet line. The backend gives the pages' addresses. */
function MetaRow({ descriptor, status, children }: {
  descriptor: ConnectorDescriptor;
  status: ConnectorStatus | null;
  children?: ReactNode;
}) {
  return (
    <p className="meta-row" data-testid="connector-meta">
      <span>{descriptor.license.spdx}</span>
      <ExternalLink href={descriptor.license.source}>Source</ExternalLink>
      {status?.links.map(({ label, url }) => <ExternalLink key={label} href={url} title={url}>{label}</ExternalLink>)}
      {children}
    </p>
  );
}

/** The program that runs now, whatever an install in progress or a failed one says. */
function installedBuild(install: ConnectorInstall): ConnectorBuild | null {
  switch (install.state) {
    case 'installed':
      return install;
    case 'not_installed':
      return null;
    default:
      return install.installed ?? null;
  }
}

function installFrom(id: string, option: ConnectorInstallOption | null): ConnectorCommand {
  return (api) => (!option || option.default ? api.install_connector(id) : api.install_connector(id, undefined, option.source));
}

/** The other ways to install a connector, for who prefers one. */
function OtherInstalls({ descriptor, options, busy, run }: {
  descriptor: ConnectorDescriptor;
  options: readonly ConnectorInstallOption[];
  busy: boolean;
  run: Run;
}) {
  return options.map((option) => (
    <Tooltip key={option.source} content={installOptionText(option)}>
      <button
        type="button"
        className="btn quiet slim"
        data-testid={`connector-install-${option.source}`}
        disabled={busy}
        onClick={() => void run(installFrom(descriptor.id, option))}
      >
        {option.kind === 'development' ? 'Build from source' : `Install from ${option.from}`}
      </button>
    </Tooltip>
  ));
}

function ConnectorPage({ descriptor, status, refusal, busy, run, libraryModels, theme }: PageProps) {
  const install = status?.install ?? { state: 'not_installed' as const };
  const hue = hueStyle(descriptor.id);

  // A program that stays while an update installs or after one fails still counts.
  if (!installedBuild(install)) {
    return (
      <article data-testid={`connector-${descriptor.id}`} aria-label={descriptor.display_name} style={hue}>
        <NotInstalled
          glyph={<ConnectorGlyph descriptor={descriptor} theme={theme} state="missing" />}
          name={descriptor.display_name}
          description={descriptor.description}
        >
          <ConnectorInstallAction descriptor={descriptor} status={status} busy={busy} run={run} />
          {refusal && <p className="message error" role="alert" data-testid="connector-refusal">{refusal}</p>}
          <MetaRow descriptor={descriptor} status={status} />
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

/** Install, its progress, or the failed stage with its reason. */
function ConnectorInstallAction({ descriptor, status, busy, run }: Omit<PageProps, 'refusal' | 'libraryModels' | 'theme'>) {
  const install = status?.install ?? { state: 'not_installed' as const };
  if (install.state === 'installing') {
    const progress = buildProgress(install);
    return (
      <div className="install-progress" data-testid="connector-install-progress">
        <ProgressTrack label={`${descriptor.display_name} install`} {...progress} />
      </div>
    );
  }
  const main = descriptor.install_options.find((option) => option.default) ?? null;
  const others = descriptor.install_options.filter((option) => !option.default);
  // Trying again means the same way again.
  const retry = install.state === 'failed' ? others.find((option) => option.kind === install.source) ?? main : main;
  const button = (
    <button
      type="button"
      className="btn primary"
      data-testid="connector-install"
      disabled={busy}
      onClick={() => void run(installFrom(descriptor.id, retry))}
    >
      {install.state === 'failed' ? 'Try again' : 'Install'}
    </button>
  );
  return (
    <>
      {!descriptor.host.qualified && (
        <p className="message warn" role="status" data-testid="connector-host-reason">
          {descriptor.host.reason ?? 'This machine is not supported.'}
        </p>
      )}
      {install.state === 'failed' && (
        <p className="message error" role="alert" data-testid="connector-install-failed">
          {stageText(install.stage, install.source)} failed: {install.reason}
        </p>
      )}
      {retry ? <Tooltip content={installOptionText(retry)}>{button}</Tooltip> : button}
      <OtherInstalls
        descriptor={descriptor}
        options={descriptor.install_options.filter((option) => option !== retry)}
        busy={busy}
        run={run}
      />
      {status?.previous_install && <GoBack id={descriptor.id} previous={status.previous_install} busy={busy} run={run} />}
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
  const installed = status ? installedBuild(status.install) : null;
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
      <MetaRow descriptor={descriptor} status={status}>
        <OtherInstalls
          descriptor={descriptor}
          options={descriptor.install_options.filter((option) => !option.default && option.kind !== installed?.source)}
          busy={busy || status?.install.state === 'installing'}
          run={run}
        />
      </MetaRow>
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
        {status?.network_notice && (
          <p className="message" role="status" data-testid="connector-notice">
            <span>From {descriptor.network.display_name}: {status.network_notice.message}</span>
            {status.network_notice.about_update && (
              <span className="note">Stop sharing and update it on this page. A command in this message is for a program that Pumas does not manage.</span>
            )}
          </p>
        )}
        {/* Before enrolment it shows at the enrolment form. */}
        {status?.shared_models_reason && status.state.state !== 'off' && (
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
          <SharedOffer descriptor={descriptor} policy={policy} libraryModels={libraryModels} busy={busy} run={run} />
          <ConnectorEnrolment descriptor={descriptor} status={status} busy={busy} run={run} />
          <ConnectorOptions descriptor={descriptor} policy={policy} busy={busy} run={run} />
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

/** Runs the program the current one replaced again; the current one is then the one to go back to. */
function GoBack({ id, previous, busy, run }: { id: string; previous: ConnectorBuild; busy: boolean; run: Run }) {
  return (
    <Tooltip content={`Runs ${previous.label} again and keeps this one`}>
      <button
        type="button"
        className="btn quiet slim"
        data-testid="connector-go-back"
        disabled={busy}
        onClick={() => void run((api) => api.restore_connector_install(id))}
      >
        <Undo2 className="i xs" aria-hidden="true" />
        Go back
      </button>
    </Tooltip>
  );
}

/** Where the installed program came from, in sentences. */
function provenanceText(install: Extract<ConnectorInstall, { state: 'installed' }>): string {
  switch (install.source) {
    case 'download':
      return [
        install.label,
        `Downloaded from ${install.url ?? 'its site'}`,
        `Installed ${formatTime(install.built_at)}`,
        `SHA-256 ${install.sha256}, as the checksum file on the same site lists it`,
      ].join('. ');
    case 'release':
      return [
        `Release ${install.git_ref} of ${install.repo}`,
        install.label,
        `Commit ${install.commit}`,
        `Installed ${formatTime(install.built_at)}`,
        `SHA-256 ${install.sha256}`,
      ].join('. ');
    default:
      return [
        `${install.source === 'development' ? 'Development build' : install.source} of ${install.repo}`,
        install.label,
        `Commit ${install.commit} on ${install.git_ref}`,
        `Built ${formatTime(install.built_at)} with Go ${install.go_version}`,
        `SHA-256 ${install.sha256}`,
      ].join('. ');
  }
}

/** A newer or a ready-made program on the connector's site, installed only when asked. */
function OfferedProgram({ descriptor, offered, installed, enrolled, busy, run }: {
  descriptor: ConnectorDescriptor;
  offered: ConnectorOfferState;
  installed: ConnectorBuild;
  enrolled: boolean;
  busy: boolean;
  run: Run;
}) {
  const { offer, error, asking, check } = offered;
  const downloaded = installed.source === 'download';
  if (error) {
    return (
      <p className="message" role="status" data-testid="connector-offer-error">
        <span>Newer versions could not be looked up: {error}</span>
        <span className="msg-actions">
          <button type="button" className="btn quiet slim" disabled={busy || asking} onClick={check}>Check again</button>
        </span>
      </p>
    );
  }
  if (!offer || offer.installed) return null;
  const option = descriptor.install_options.find((candidate) => candidate.source === offer.source) ?? null;
  const name = offer.version ?? 'A program with no version named';
  return (
    <p className="message" role="status" data-testid="connector-offer">
      <span>
        {downloaded
          ? `${name} is available. This one stays until the new one works, and you can go back to it.`
          : `${name} is available ready-made. ${enrolled ? 'Your enrolment stays, and you' : 'You'} can go back to this build.`}
      </span>
      <span className="msg-actions">
        <button
          type="button"
          className="btn slim"
          data-testid="connector-offer-install"
          disabled={busy}
          onClick={() => void run(installFrom(descriptor.id, option))}
        >
          {downloaded ? 'Update' : 'Use the ready-made one'}
        </button>
      </span>
    </p>
  );
}

/** The facts strip: the program, the shared models and the calls, live. */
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
  const installed = installedBuild(install);
  // A build is renewed by building again; a download only when its site offers another one.
  const rebuild = descriptor.install_options.find((option) => option.kind === installed?.source && option.kind !== 'download');
  const notice = status.network_notice?.about_update ? status.network_notice.time : null;
  const offered = useConnectorOffer(descriptor.id, installed?.sha256 ?? null, notice);
  const calls = callTotal(status.session);

  return (
    <>
      {install.state === 'failed' && (
        <div className="page-notes">
          <p className="message error" role="alert" data-testid="connector-install-failed">
            Update failed at {stageText(install.stage, install.source).toLowerCase()}: {install.reason}
          </p>
        </div>
      )}
      {installed && install.state !== 'installing' && (
        <div className="page-notes">
          <OfferedProgram descriptor={descriptor} offered={offered} installed={installed} enrolled={status.enrolment.state === 'enrolled'} busy={busy} run={run} />
        </div>
      )}
      <dl className="facts" data-testid="connector-status">
        <Fact icon={<Bookmark className="i xs" aria-hidden="true" />} label="Version" testId="connector-version">
          <span className="mono">{installed?.label}</span>
          {offered.offer?.installed && <span className="note">Newest</span>}
          {install.state === 'installed' && (
            <DetailsTip label="Build details" content={provenanceText(install)} testId="connector-provenance" />
          )}
          {install.state === 'installing' ? (
            <ProgressTrack label={`${descriptor.display_name} update`} {...buildProgress(install)} />
          ) : (
            <span className="fact-actions">
              {rebuild && (
                <Tooltip content={rebuild.kind === 'development'
                  ? 'Builds the newest commit; keeps this build if nothing changed'
                  : installOptionText(rebuild)}
                >
                  <button
                    type="button"
                    className="btn quiet slim"
                    data-testid="connector-update"
                    disabled={busy}
                    onClick={() => void run(installFrom(descriptor.id, rebuild))}
                  >
                    <CircleArrowUp className="i xs" aria-hidden="true" />
                    {rebuild.kind === 'development' ? 'Build again' : 'Update'}
                  </button>
                </Tooltip>
              )}
              {offered.offer?.installed && (
                <button
                  type="button"
                  className="btn quiet slim"
                  data-testid="connector-check"
                  disabled={busy || offered.asking}
                  onClick={offered.check}
                >
                  <RefreshCw className="i xs" aria-hidden="true" />
                  Check for updates
                </button>
              )}
              {status.previous_install && <GoBack id={descriptor.id} previous={status.previous_install} busy={busy} run={run} />}
            </span>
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
