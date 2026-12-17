import { Power, Share2, Square } from 'lucide-react';
import type { ConnectorDescriptor, ConnectorStatus } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import { useConnectors, type ConnectorCommand } from '../../../hooks/useConnectors';
import { ConnectorEnrolment, ConnectorInstall, ConnectorNotice } from './ConnectorSetup';
import { ConnectorPolicy } from './ConnectorPolicy';
import { callTotal, connectorStateText, formatCount, formatTime, usageLines } from './connectorText';

interface SharingPageProps {
  libraryModels: readonly ModelInfo[];
}

/**
 * Sharing: one panel per connector plugin (ADR 0017 s6). A projection of the
 * backend's descriptors and live status; every refusal shows the backend's reason.
 */
export function SharingPage({ libraryModels }: SharingPageProps) {
  const { descriptors, statuses, loadError, refusals, busy, run } = useConnectors();
  return (
    <div className="view" data-testid="sharing-view">
      <div className="view-head">
        <div>
          <h1>Sharing</h1>
          <div className="sub">Lend this machine’s served models to a network when you are not using them</div>
        </div>
      </div>
      {loadError && <p className="message error" role="alert">{loadError}</p>}
      {descriptors === null ? (
        <p className="note" role="status">Loading…</p>
      ) : descriptors.length === 0 ? (
        <p className="note">No connector plugins are registered.</p>
      ) : (
        descriptors.map((descriptor) => (
          <ConnectorPanel
            key={descriptor.id}
            descriptor={descriptor}
            status={statuses.get(descriptor.id) ?? null}
            refusal={refusals.get(descriptor.id) ?? null}
            busy={busy.has(descriptor.id)}
            run={(command) => run(descriptor.id, command)}
            libraryModels={libraryModels}
          />
        ))
      )}
    </div>
  );
}

interface PanelProps {
  descriptor: ConnectorDescriptor;
  status: ConnectorStatus | null;
  refusal: string | null;
  busy: boolean;
  run: (command: ConnectorCommand) => Promise<boolean>;
  libraryModels: readonly ModelInfo[];
}

function ConnectorPanel({ descriptor, status, refusal, busy, run, libraryModels }: PanelProps) {
  const id = descriptor.id;
  const state = status ? connectorStateText(status.state) : null;
  const policy = status?.policy ?? null;
  const installed = status?.install.state === 'installed';
  const stopping = status?.state.state === 'stopping' ? status.state : null;

  return (
    <article data-testid={`connector-${id}`} aria-label={descriptor.display_name}>
      <div className="p-head">
        <Share2 className="i lg" aria-hidden="true" />
        <div>
          <h1>{descriptor.display_name}</h1>
          <div className="state" role="status" data-testid="connector-state">
            <i className={status?.state.state === 'online' ? 'on' : ''} aria-hidden="true" />
            {state ? state.title : 'Not running'}
            {state?.detail && <span className="note" data-testid="connector-state-reason">{state.detail}</span>}
          </div>
        </div>
        {installed && policy && (
          <div className="end">
            {policy.sharing ? (
              <>
                <button
                  type="button"
                  className="btn"
                  data-testid="connector-stop"
                  disabled={busy || Boolean(stopping)}
                  title="Lets calls in progress finish first"
                  onClick={() => void run((api) => api.set_connector_sharing(id, false, false))}
                >
                  <Square className="i sm" aria-hidden="true" />
                  Stop sharing
                </button>
                <button
                  type="button"
                  className="btn quiet"
                  data-testid="connector-stop-now"
                  disabled={busy}
                  title="Ends calls in progress"
                  onClick={() => void run((api) => api.set_connector_sharing(id, false, true))}
                >
                  Stop now
                </button>
              </>
            ) : (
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
            )}
          </div>
        )}
      </div>
      <p className="note" style={{ marginBottom: 18 }}>{descriptor.description}</p>
      {refusal && <p className="message error" role="alert" data-testid="connector-refusal">{refusal}</p>}
      {stopping && (
        <p className="message" role="status" data-testid="connector-draining">
          Finishing calls in progress{stopping.waiting_on.length ? `: waiting on ${stopping.waiting_on.join(', ')}` : ''}.
        </p>
      )}

      <ConnectorInstall descriptor={descriptor} status={status} busy={busy} run={run} />
      {installed && policy && (
        <>
          {!policy.notice_current && <ConnectorNotice descriptor={descriptor} busy={busy} run={run} />}
          <ConnectorEnrolment descriptor={descriptor} status={status} busy={busy} run={run} />
          <ConnectorPolicy descriptor={descriptor} policy={policy} libraryModels={libraryModels} busy={busy} run={run} />
        </>
      )}
      {status && <ConnectorStatusFacts status={status} />}
    </article>
  );
}

function ConnectorStatusFacts({ status }: { status: ConnectorStatus }) {
  const enrolment = status.enrolment.state === 'enrolled' ? status.enrolment : null;
  const missing = status.state.state === 'off' ? status.state.missing : [];
  return (
    <section className="section" aria-labelledby="connector-status-h" data-testid="connector-status">
      <div className="sec-h">
        <h2 id="connector-status-h">Status
        </h2>
      </div>
      {missing.length > 0 && (
        <ul className="note" data-testid="connector-missing">
          {missing.map((blocker) => <li key={blocker.code}>{blocker.reason}</li>)}
        </ul>
      )}
      {status.shared_models_reason && (
        <p className="message warn" role="status" data-testid="connector-shared-models-reason">{status.shared_models_reason}</p>
      )}
      {status.last_error && (
        <p className="message error" data-testid="connector-last-error">
          {formatTime(status.last_error.time)}: {status.last_error.message}
        </p>
      )}
      <dl className="facts">
        <div className="fact"><dt>Box</dt><dd data-testid="connector-box">{enrolment?.box_name ?? 'Not enrolled'}</dd></div>
        <div className="fact"><dt>Server</dt><dd className="mono" data-testid="connector-server-shown">{enrolment?.server ?? '—'}</dd></div>
        <div className="fact">
          <dt>Shared models served</dt>
          <dd data-testid="connector-shared-served">
            {status.policy.served_models
              .flatMap((model) => (model.shared_as ? [model.shared_as] : []))
              .join(', ') || 'None'}
          </dd>
        </div>
        <div className="fact"><dt>Calls in progress</dt><dd data-testid="connector-in-flight">{status.in_flight}</dd></div>
        <div className="fact" title={usageLines(status.session).join('\n')}>
          <dt>This session</dt>
          <dd data-testid="connector-session">
            {formatCount(callTotal(status.session))} calls, {formatCount(status.session.tokens_in)} in / {formatCount(status.session.tokens_out)} out tokens
          </dd>
        </div>
        <div className="fact" title={usageLines(status.totals).join('\n')}>
          <dt>All time</dt>
          <dd data-testid="connector-totals">
            {formatCount(callTotal(status.totals))} calls, {formatCount(status.totals.tokens_in)} in / {formatCount(status.totals.tokens_out)} out tokens
          </dd>
        </div>
      </dl>
    </section>
  );
}
