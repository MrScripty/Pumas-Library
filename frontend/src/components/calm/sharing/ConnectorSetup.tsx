import { useState } from 'react';
import { Check, Download, ExternalLink as ExternalLinkIcon } from 'lucide-react';
import type { ConnectorDescriptor, ConnectorStatus } from '@pumas/desktop-contract';
import { ExternalLink } from '../../ui/ExternalLink';
import type { ConnectorCommand } from '../../../hooks/useConnectors';
import { formatTime } from './connectorText';

type Run = (command: ConnectorCommand) => Promise<boolean>;

interface SectionProps {
  descriptor: ConnectorDescriptor;
  status: ConnectorStatus | null;
  busy: boolean;
  run: Run;
}

/** Install, with the build stage while it runs and the provenance once done (ADR 0017 s7). */
export function ConnectorInstall({ descriptor, status, busy, run }: SectionProps) {
  const install = status?.install ?? { state: 'not_installed' as const };
  const id = descriptor.id;
  return (
    <section className="section" aria-labelledby="connector-install-h" data-testid="connector-install-section">
      <div className="sec-h">
        <h2 id="connector-install-h">Connector program</h2>
        <p>Built on this machine and run as a separate process; never bundled with Pumas</p>
      </div>
      {!descriptor.host.qualified && (
        <p className="message warn" role="status" data-testid="connector-host-reason">
          {descriptor.host.reason ?? 'This machine is not supported.'}
        </p>
      )}
      {install.state === 'installed' ? (
        <dl className="facts" data-testid="connector-provenance">
          <div className="fact"><dt>Source</dt><dd>{install.source === 'development' ? 'Development build' : install.source}</dd></div>
          <div className="fact">
            <dt>Repository</dt>
            <dd><ExternalLink href={install.repo} className="mono">{install.repo}</ExternalLink></dd>
          </div>
          <div className="fact"><dt>Commit</dt><dd className="mono" title={install.commit}>{install.commit.slice(0, 12)}</dd></div>
          <div className="fact"><dt>Branch</dt><dd className="mono">{install.git_ref}</dd></div>
          <div className="fact">
            <dt>Licence</dt>
            <dd>
              {descriptor.license.spdx}
              <ExternalLink href={descriptor.license.source}>source</ExternalLink>
            </dd>
          </div>
          <div className="fact"><dt>Built with</dt><dd>Go {install.go_version}</dd></div>
          <div className="fact"><dt>SHA-256</dt><dd className="mono" title={install.sha256}>{install.sha256.slice(0, 16)}</dd></div>
        </dl>
      ) : install.state === 'installing' ? (
        <div role="status" data-testid="connector-install-progress">
          <p className="note">Building: {install.stage}</p>
          <div className="loadbar"><div style={{ width: '40%' }} /></div>
        </div>
      ) : (
        <div>
          {install.state === 'failed' && (
            <p className="message error" role="alert" data-testid="connector-install-failed">
              {install.stage}: {install.reason}
            </p>
          )}
          <p className="note">
            {descriptor.license.spdx} licence, from {' '}
            <ExternalLink href={descriptor.license.source}>its source</ExternalLink>.
          </p>
          <button
            type="button"
            className="btn primary"
            data-testid="connector-install"
            disabled={busy}
            onClick={() => void run((api) => api.install_connector(id))}
          >
            <Download className="i sm" aria-hidden="true" />
            {install.state === 'failed' ? 'Try the install again' : 'Install'}
          </button>
        </div>
      )}
    </section>
  );
}

/** The privacy notice: ADR 0017 section 3's four points, with the backend's disclosures. */
export function ConnectorNotice({ descriptor, busy, run }: Omit<SectionProps, 'status'>) {
  const { notice, network } = descriptor;
  return (
    <section className="section panel" aria-labelledby="connector-notice-h" data-testid="connector-notice">
      <div className="sec-h">
        <h2 id="connector-notice-h">Before you share</h2>
        <p>Notice version {notice.version}</p>
      </div>
      <ul style={{ listStyle: 'disc', paddingLeft: 20, margin: '0 0 14px', display: 'grid', gap: 4 }}>
        <li>Strangers’ prompts and files run on this machine.</li>
        <li>This machine can read them: Pumas, the runtimes, the operating system and anyone with access to it.</li>
        <li>Pumas writes no shared prompt or answer text to its own logs.</li>
        <li>
          {network.display_name}’s operator receives:
          <ul data-testid="connector-notice-discloses" style={{ listStyle: 'circle', paddingLeft: 20, marginTop: 4 }}>
            {notice.discloses.map((fact) => <li key={fact}>{fact}</li>)}
          </ul>
        </li>
      </ul>
      <button
        type="button"
        className="btn primary"
        data-testid="connector-notice-accept"
        disabled={busy}
        onClick={() => void run((api) => api.accept_connector_notice(descriptor.id, notice.version))}
      >
        <Check className="i sm" aria-hidden="true" />
        I understand
      </button>
    </section>
  );
}

/** The label for the code the enrolment field takes when the network names none. */
const GENERIC_CODE_LABEL = 'Invite code';

/**
 * Enrolment: the code the network issues, then the confirmation code to type on
 * the network's page. The label, the steps and the page that issues the code
 * come from the connector's descriptor; without them the generic wording shows.
 */
export function ConnectorEnrolment({ descriptor, status, busy, run }: SectionProps) {
  const [invite, setInvite] = useState('');
  const [server, setServer] = useState('');
  const [confirmRemove, setConfirmRemove] = useState(false);
  const enrolment = status?.enrolment ?? { state: 'not_enrolled' as const };
  const { network, id } = descriptor;
  const codeLabel = network.enroll_code_label ?? GENERIC_CODE_LABEL;
  const steps = network.enroll_steps;
  const enrollPage = network.enroll_url ?? network.homepage;
  const awaiting = status?.state.state === 'awaiting_confirmation' ? status.state : null;
  const code = awaiting?.confirm_code ?? (enrolment.state === 'enrolling' ? enrolment.confirm_code : null);
  const expires = awaiting?.expires_at ?? (enrolment.state === 'enrolling' ? enrolment.expires_at : null);

  return (
    <section className="section" aria-labelledby="connector-enrol-h" data-testid="connector-enrolment">
      <div className="sec-h">
        <h2 id="connector-enrol-h">This box on {network.display_name}
        </h2>
      </div>
      {enrolment.state === 'enrolled' ? (
        <div data-testid="connector-enrolled">
          <p className="message" role="status">
            Enrolled as <b>{enrolment.box_name}</b> on <span className="mono">{enrolment.server}</span> since{' '}
            {formatTime(enrolment.enrolled_at)}.
          </p>
          <p className="note" data-testid="connector-token-place">
            {enrolment.token === 'keychain'
              ? 'The box token is stored in the OS keychain.'
              : 'The box token is kept for this session only; you will enrol again after a restart.'}
            {enrolment.token_reason ? ` ${enrolment.token_reason}` : ''}
          </p>
          {confirmRemove ? (
            <div className="message warn" role="alert" data-testid="connector-remove-warning">
              Pumas forgets this enrolment and its token. The box stays registered on {network.display_name}; remove it
              on <ExternalLink href={network.homepage}>the network’s page</ExternalLink> too.
              <div style={{ display: 'flex', gap: 8, marginTop: 8 }}>
                <button
                  type="button"
                  className="btn"
                  data-testid="connector-remove-enrolment-confirm"
                  disabled={busy}
                  onClick={() => void run((api) => api.remove_connector_enrollment(id)).then(() => setConfirmRemove(false))}
                >
                  Remove enrolment
                </button>
                <button type="button" className="btn quiet" onClick={() => setConfirmRemove(false)}>Keep it</button>
              </div>
            </div>
          ) : (
            <button type="button" className="btn" data-testid="connector-remove-enrolment" onClick={() => setConfirmRemove(true)}>
              Remove enrolment…
            </button>
          )}
        </div>
      ) : enrolment.state === 'enrolling' || awaiting ? (
        <div data-testid="connector-enrolling" role="status">
          {code ? (
            <>
              <p>
                Type this code on <ExternalLink href={enrollPage}>{network.display_name}’s page</ExternalLink> to
                confirm this box:
              </p>
              <p className="mono" style={{ fontSize: 22, letterSpacing: '0.12em' }} data-testid="connector-confirm-code">
                {code}
              </p>
              {expires && <p className="note" data-testid="connector-confirm-expiry">Expires {formatTime(expires)}</p>}
            </>
          ) : (
            <p className="note">Asking {network.display_name} for a confirmation code…</p>
          )}
          <button
            type="button"
            className="btn"
            data-testid="connector-enrol-cancel"
            disabled={busy}
            onClick={() => void run((api) => api.cancel_connector_enrollment(id))}
          >
            Cancel
          </button>
        </div>
      ) : (
        <form
          onSubmit={(event) => {
            event.preventDefault();
            void run((api) => api.start_connector_enrollment(id, invite.trim(), server.trim() || undefined));
          }}
        >
          {enrolment.state === 'failed' && (
            <p className="message error" role="alert" data-testid="connector-enrol-failed">{enrolment.reason}</p>
          )}
          {steps.length > 0 && (
            <ol
              id="connector-enrol-steps"
              data-testid="connector-enrol-steps"
              aria-label={`How to get your ${codeLabel.toLowerCase()}`}
              style={{ listStyle: 'decimal', paddingLeft: 20, margin: '0 0 10px', display: 'grid', gap: 4 }}
            >
              {steps.map((step, index) => <li key={index}>{step}</li>)}
            </ol>
          )}
          {network.enroll_url && (
            <ExternalLink href={network.enroll_url} className="btn" title={network.enroll_url}>
              <ExternalLinkIcon className="i sm" aria-hidden="true" />
              Get your code
            </ExternalLink>
          )}
          <label className="field">
            <span>{codeLabel}<small>From {network.display_name}</small></span>
            <input
              className="input"
              data-testid="connector-invite-code"
              value={invite}
              autoComplete="off"
              aria-describedby={steps.length > 0 ? 'connector-enrol-steps' : undefined}
              onChange={(event) => setInvite(event.target.value)}
            />
          </label>
          {network.server_override && (
            <label className="field">
              <span>Server<small>Leave empty for {network.default_server}</small></span>
              <input
                className="input"
                data-testid="connector-server"
                value={server}
                placeholder={network.default_server}
                onChange={(event) => setServer(event.target.value)}
              />
            </label>
          )}
          <button type="submit" className="btn primary" data-testid="connector-enrol" disabled={busy || !invite.trim()}>
            Enrol this box
          </button>
        </form>
      )}
    </section>
  );
}
