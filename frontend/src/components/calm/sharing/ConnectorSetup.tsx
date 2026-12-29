import { useEffect, useState } from 'react';
import { Check, ChevronRight, ExternalLink as ExternalLinkIcon } from 'lucide-react';
import type { ConnectorBlocker, ConnectorDescriptor, ConnectorStatus } from '@pumas/desktop-contract';
import { ExternalLink } from '../../ui/ExternalLink';
import type { ConnectorCommand } from '../../../hooks/useConnectors';
import { useEnrolmentCode } from '../../../hooks/useEnrolmentCode';
import { disclosureText, formatTime } from './connectorText';

type Run = (command: ConnectorCommand) => Promise<boolean>;

interface SectionProps {
  descriptor: ConnectorDescriptor;
  status: ConnectorStatus | null;
  busy: boolean;
  run: Run;
}

/**
 * The privacy notice (ADR 0017 s3): what the network's operator receives,
 * from the backend's disclosures, and the four points in full behind a
 * disclosure.
 */
export function ConnectorNotice({ descriptor, busy, run }: Omit<SectionProps, 'status'>) {
  const { notice, network } = descriptor;
  return (
    <section className="section panel" aria-labelledby="connector-notice-h" data-testid="connector-notice">
      <div className="sec-h">
        <h2 id="connector-notice-h">Before you share</h2>
        <p>Notice {notice.version}</p>
      </div>
      <p className="note" style={{ margin: '0 0 6px' }}>{network.display_name} sees:</p>
      <ul className="chips" data-testid="connector-notice-discloses">
        {notice.discloses.map((code) => <li key={code}>{disclosureText(code)}</li>)}
      </ul>
      <details className="adv" data-testid="connector-notice-full">
        <summary>
          <span className="chev"><ChevronRight className="i sm" aria-hidden="true" /></span>
          What sharing means
        </summary>
        <ul className="notice-points">
          <li>Strangers’ prompts and files run on this machine.</li>
          <li>This machine can read them: Pumas, the runtimes, the operating system and anyone with access to it.</li>
          <li>Pumas writes no shared prompt or answer text to its own logs.</li>
          <li>{network.display_name}’s operator receives only what is listed above.</li>
        </ul>
      </details>
      <button
        type="button"
        className="btn primary"
        style={{ marginTop: 14 }}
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

/** How long typing a server has to pause before it is read. */
const SERVER_PAUSE_MS = 600;

/** The label for the code the enrolment field takes when the network names none. */
const GENERIC_CODE_LABEL = 'Invite code';

/**
 * Enrolment: what the backend still needs first, the code the network issues,
 * then the confirmation code to type on the network's page. The label, the steps and the page that issues the
 * code come from the connector's descriptor; without them generic wording shows.
 */
export function ConnectorEnrolment({ descriptor, status, busy, run }: SectionProps) {
  const enrolment = status?.enrolment ?? { state: 'not_enrolled' as const };
  const awaiting = status?.state.state === 'awaiting_confirmation' ? status.state : null;
  const enrolling = enrolment.state === 'enrolling' || Boolean(awaiting);
  // The chosen server outlives the form, so a retry after a cancel or a
  // failure goes to the same server.
  const [server, setServer] = useState('');
  return (
    <section className="section" aria-labelledby="connector-enrol-h" data-testid="connector-enrolment">
      <div className="sec-h">
        <h2 id="connector-enrol-h">Enrolment</h2>
      </div>
      {enrolment.state === 'enrolled' ? (
        <Enrolled descriptor={descriptor} website={status?.links[0]?.url} enrolment={enrolment} busy={busy} run={run} />
      ) : enrolling ? (
        <Enrolling descriptor={descriptor} status={status} busy={busy} run={run} />
      ) : (
        <EnrolForm
          descriptor={descriptor}
          failure={enrolment.state === 'failed' ? enrolment.reason : null}
          missing={status?.state.state === 'off' ? status.state.missing.filter((blocker) => blocker.blocks_enrolment) : []}
          note={status?.shared_models_reason ?? null}
          server={server}
          onServer={setServer}
          busy={busy}
          run={run}
        />
      )}
    </section>
  );
}

function EnrolForm({ descriptor, failure, missing, note, server, onServer, busy, run }: {
  descriptor: ConnectorDescriptor;
  failure: string | null;
  missing: readonly ConnectorBlocker[];
  note: string | null;
  server: string;
  onServer: (server: string) => void;
  busy: boolean;
  run: Run;
}) {
  const [invite, setInvite] = useState('');
  // A chosen server stays in view when the form comes back.
  const [serverShown] = useState(() => Boolean(server.trim()));
  const { network, id } = descriptor;
  const codeLabel = network.enroll_code_label ?? GENERIC_CODE_LABEL;
  const steps = network.enroll_steps;
  // A server is asked about once it is whole: when typing pauses or the field is left.
  const chosen = server.trim();
  const [settled, setSettled] = useState(chosen);
  useEffect(() => {
    const timer = window.setTimeout(() => setSettled(chosen), SERVER_PAUSE_MS);
    return () => window.clearTimeout(timer);
  }, [chosen]);
  const answer = useEnrolmentCode(id, invite.trim(), settled);
  const code = settled === chosen ? answer : null;
  const reason = code && !code.success ? code.reason ?? 'The backend refused this without giving a reason.' : null;
  const refused = code?.server_refused ? null : reason;
  const serverRefused = code?.server_refused ? reason : null;
  const described = [steps.length > 0 && 'connector-enrol-steps', (refused || code?.command) && 'connector-code-read'].filter(Boolean).join(' ');
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (missing.length > 0 || reason) return;
        // The server a command names was shown below the field.
        void run((api) => api.start_connector_enrollment(id, invite.trim(), chosen || code?.server || undefined));
      }}
    >
      {failure && <p className="message error" role="alert" data-testid="connector-enrol-failed">{failure}</p>}
      {missing.length > 0 && (
        <ul id="connector-enrol-missing" className="blockers" aria-label="Before you enrol" data-testid="connector-enrol-missing">
          {missing.map((blocker) => <li key={blocker.code}>{blocker.reason}</li>)}
        </ul>
      )}
      {note && <p className="note" data-testid="connector-enrol-note">{note}</p>}
      {steps.length > 0 && (
        <ol
          id="connector-enrol-steps"
          className="steps"
          data-testid="connector-enrol-steps"
        >
          {steps.map((step, index) => <li key={index}>{step}</li>)}
        </ol>
      )}
      <div className="enrol-row">
        <label className="enrol-code">
          <span className="lbl">{codeLabel}</span>
          <input
            className="input"
            data-testid="connector-invite-code"
            value={invite}
            autoComplete="off"
            spellCheck={false}
            aria-describedby={described || undefined}
            aria-invalid={refused ? true : undefined}
            onChange={(event) => setInvite(event.target.value)}
          />
        </label>
        {/* The page issues codes for the default server only. */}
        {network.enroll_url && !server.trim() && (
          <ExternalLink href={network.enroll_url} className="btn" title={network.enroll_url}>
            <ExternalLinkIcon className="i sm" aria-hidden="true" />
            Get your code
          </ExternalLink>
        )}
        <button
          type="submit"
          className="btn primary"
          data-testid="connector-enrol"
          disabled={busy || !invite.trim() || missing.length > 0 || Boolean(reason)}
          aria-describedby={missing.length > 0 ? 'connector-enrol-missing' : undefined}
        >
          Enrol
        </button>
      </div>
      <div id="connector-code-read" role="status">
        {refused ? (
          <p className="message warn" data-testid="connector-code-refused">{refused}</p>
        ) : code?.command && (
          <p className="note enrol-read" data-testid="connector-code-command">
            Pumas takes the code from this command and does not run it.
            {code.server && <> It enrols with <b>{code.server}</b>, the server the command names.</>}
          </p>
        )}
      </div>
      {network.server_override && (
        <details className="adv" data-testid="connector-server-options" open={serverShown}>
          <summary>
            <span className="chev"><ChevronRight className="i sm" aria-hidden="true" /></span>
            Server
          </summary>
          <label className="field">
            <span>Server<small>Empty uses {network.default_server}</small></span>
            <input
              className="input"
              data-testid="connector-server"
              value={server}
              placeholder={network.default_server}
              aria-describedby={serverRefused ? 'connector-server-read' : undefined}
              aria-invalid={serverRefused ? true : undefined}
              onChange={(event) => onServer(event.target.value)}
              onBlur={() => setSettled(chosen)}
            />
          </label>
        </details>
      )}
      {/* Outside the details, so that it shows when they are closed. */}
      <div id="connector-server-read" role="status">
        {serverRefused && <p className="message warn" data-testid="connector-server-refused">{serverRefused}</p>}
      </div>
    </form>
  );
}

function Enrolling({ descriptor, status, busy, run }: SectionProps) {
  const { network, id } = descriptor;
  const enrolment = status?.enrolment;
  const awaiting = status?.state.state === 'awaiting_confirmation' ? status.state : null;
  const code = awaiting?.confirm_code ?? (enrolment?.state === 'enrolling' ? enrolment.confirm_code : null);
  const expires = awaiting?.expires_at ?? (enrolment?.state === 'enrolling' ? enrolment.expires_at : null);
  return (
    <div className="confirm" data-testid="connector-enrolling" role="status">
      {code ? (
        <>
          {/* A new tab of the network's page cannot confirm: the enrolment lives in the tab that started it. */}
          <span className="lbl">Type it on {network.display_name}, in the browser tab where you got your code</span>
          <span className="confirm-code mono" data-testid="connector-confirm-code">{code}</span>
          {expires && <span className="note" data-testid="connector-confirm-expiry">Expires {formatTime(expires)}</span>}
        </>
      ) : (
        <span className="note">
          {status?.state.state === 'stopping' ? 'Ending the enrolment…' : `Asking ${network.display_name} for a code…`}
        </span>
      )}
      <div className="confirm-actions">
        <button
          type="button"
          className="btn quiet"
          data-testid="connector-enrol-cancel"
          disabled={busy}
          onClick={() => void run((api) => api.cancel_connector_enrollment(id))}
        >
          Cancel
        </button>
      </div>
    </div>
  );
}

type EnrolledState = Extract<ConnectorStatus['enrolment'], { state: 'enrolled' }>;

function Enrolled({ descriptor, website, enrolment, busy, run }: {
  descriptor: ConnectorDescriptor;
  /** The network's site on the server of the enrolment, its first link. */
  website: string | undefined;
  enrolment: EnrolledState;
  busy: boolean;
  run: Run;
}) {
  const [confirmRemove, setConfirmRemove] = useState(false);
  const { network, id } = descriptor;
  const tokenPlace = enrolment.token === 'keychain' ? 'Token in the OS keychain' : 'Token kept for this session only';
  return (
    <div data-testid="connector-enrolled">
      <div className="enrolled-row">
        <span>
          <b>{enrolment.box_name}</b> <span className="note">on {enrolment.server}</span>
        </span>
        <span className="note" data-testid="connector-token-place" title={enrolment.token_reason ?? undefined}>
          {tokenPlace}
          {enrolment.token_reason ? `: ${enrolment.token_reason}` : ''}
        </span>
        {!confirmRemove && (
          <button type="button" className="btn quiet" data-testid="connector-remove-enrolment" onClick={() => setConfirmRemove(true)}>
            Remove…
          </button>
        )}
      </div>
      {confirmRemove && (
        <div className="message warn" role="alert" data-testid="connector-remove-warning">
          <span>
            Pumas forgets the token; the box stays registered on {network.display_name}.{' '}
            <ExternalLink href={website ?? network.homepage}>Remove it there too</ExternalLink>.
          </span>
          <span className="msg-actions">
            <button
              type="button"
              className="btn"
              data-testid="connector-remove-enrolment-confirm"
              disabled={busy}
              onClick={() => void run((api) => api.remove_connector_enrollment(id)).then(() => setConfirmRemove(false))}
            >
              Remove
            </button>
            <button type="button" className="btn quiet" onClick={() => setConfirmRemove(false)}>Keep</button>
          </span>
        </div>
      )}
    </div>
  );
}
