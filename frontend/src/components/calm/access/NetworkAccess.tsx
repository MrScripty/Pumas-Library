import { useState } from 'react';
import { Copy } from 'lucide-react';
import type { NetworkEndpointSettingsInput, NetworkEndpointStatus } from '../../../types/api-access';
import { useNetworkEndpoint } from '../../../hooks/useNetworkEndpoint';
import { takeFocus } from '../../../utils/takeFocus';
import { ConfirmationDialog } from '../../ConfirmationDialog';
import { RowAct } from '../RowAct';
import { formatDay } from './accessText';

type Change = ReturnType<typeof useNetworkEndpoint>['change'];
type Copies = (text: string, what: string) => void;

/**
 * Access to the models for containers and other computers (ADR 0020). A
 * projection of the backend, which finds the addresses, checks every choice
 * and gives each reason shown here.
 */
export function NetworkAccess({ onCopy }: { onCopy: Copies }) {
  const { status, refusal, busy, change } = useNetworkEndpoint();
  const [editing, setEditing] = useState(false);
  if (!status) {
    return refusal && <p className="message error" role="alert">{refusal}</p>;
  }
  const { settings } = status;
  const toggle = async () => {
    // Disabling the switch while it saves would take the focus from it. "Off"
    // never waits: the backend then ends what is under way.
    if (busy && !status.enabled) return;
    if (!status.enabled && !settings) setEditing(true);
    else await change((api) => api.set_network_endpoint({ enabled: !status.enabled }));
  };
  return (
    <section className="section" aria-labelledby="access-network-h" data-testid="access-network">
      <div className="sec-h">
        <h2 id="access-network-h">Network</h2>
        <p>For containers and other computers. Each app needs an endpoint key.</p>
        {settings && !status.set_by_flags && (
          <div className="end">
            <button type="button" className="btn" disabled={busy || editing} onClick={() => setEditing(true)}>Change</button>
          </div>
        )}
      </div>
      {refusal && <p className="message error" role="alert">{refusal}</p>}
      {status.problem && status.problem !== refusal && (
        <p className="message error" role="alert">{status.problem}</p>
      )}
      <div className="field">
        <span id="access-network-on">
          Answer apps on the network
          {status.set_by_flags && <small>Set by the command line of this run</small>}
        </span>
        <button
          type="button"
          className="switch"
          role="switch"
          aria-checked={status.enabled}
          aria-labelledby="access-network-on"
          disabled={status.set_by_flags}
          onClick={() => void toggle()}
        />
      </div>
      {editing ? (
        <Settings
          status={status}
          busy={busy}
          onCancel={() => setEditing(false)}
          onSave={async (next) => {
            if (await change((api) => api.set_network_endpoint({ enabled: true, settings: next }))) setEditing(false);
          }}
        />
      ) : (
        settings && status.enabled && <Connecting status={status} onCopy={onCopy} />
      )}
      {/* Also while it is off: a certificate that has ended keeps it from being turned on. */}
      {!editing && settings?.encryption === 'tls' && status.certificate && (
        <Certificate certificate={status.certificate} busy={busy || status.set_by_flags} change={change} onCopy={onCopy} />
      )}
    </section>
  );
}

const placeOf = (address: { interface: string; address: string }) => `${address.interface} ${address.address}`;

function Settings({ status, busy, onSave, onCancel }: {
  status: NetworkEndpointStatus;
  busy: boolean;
  onSave: (settings: NetworkEndpointSettingsInput) => Promise<void>;
  onCancel: () => void;
}) {
  const { settings } = status;
  const [place, setPlace] = useState(settings ? placeOf(settings) : '');
  const [port, setPort] = useState(settings ? String(settings.port) : '');
  const [plain, setPlain] = useState(settings?.encryption === 'none');
  const [names, setNames] = useState(settings?.host_names.join(', ') ?? '');
  const address = status.addresses.find((entry) => placeOf(entry) === place);
  const plainRefusal = address?.plain_http_refusal ?? null;
  return (
    <form
      className="access-form"
      aria-label="Network access"
      onSubmit={(event) => {
        event.preventDefault();
        if (!address) return;
        void onSave({
          interface: address.interface,
          address: address.address,
          port: Number(port),
          encryption: plain && !plainRefusal ? 'none' : 'tls',
          host_names: names.split(',').map((name) => name.trim()).filter(Boolean),
        });
      }}
    >
      <label>
        <span className="lbl">Address</span>
        <select ref={takeFocus} className="input" required value={address ? place : ''} onChange={(event) => setPlace(event.target.value)}>
          <option value="" disabled>Choose</option>
          {status.addresses.map((entry) => (
            <option key={placeOf(entry)} value={placeOf(entry)}>{`${entry.address} (${entry.interface})`}</option>
          ))}
        </select>
      </label>
      <label>
        <span className="lbl">Port</span>
        <input className="input" type="number" required min={1} max={65535} value={port} onChange={(event) => setPort(event.target.value)} placeholder="9400" />
      </label>
      <label>
        <span className="lbl">Encryption</span>
        <select
          className="input"
          disabled={!address || Boolean(plainRefusal)}
          value={plain && !plainRefusal ? 'none' : 'tls'}
          onChange={(event) => setPlain(event.target.value === 'none')}
        >
          <option value="tls">Encrypted (HTTPS)</option>
          <option value="none">None (HTTP)</option>
        </select>
      </label>
      <label>
        <span className="lbl">Other names (optional)</span>
        <input className="input" value={names} onChange={(event) => setNames(event.target.value)} placeholder="desk.local" />
      </label>
      {address && (
        <p className="note filters" data-testid="access-network-reach">
          <strong>Who can connect:</strong> {address.who_can_connect}
        </p>
      )}
      {status.encryption_unavailable && !(plain && !plainRefusal) && (
        <p className="message error filters" role="alert">{status.encryption_unavailable}</p>
      )}
      <button type="submit" className="btn primary" disabled={busy || !address || !port}>{status.enabled ? 'Save' : 'Turn on'}</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}

/** What a client needs besides the certificate: the base URL and examples. */
function Connecting({ status, onCopy }: {
  status: NetworkEndpointStatus;
  onCopy: Copies;
}) {
  const { settings, firewall } = status;
  const reach = status.addresses.find((entry) => settings && placeOf(entry) === placeOf(settings));
  return (
    <>
      {status.base_url && <CopyLine text={status.base_url} label="Copy the base URL" what="Base URL" onCopy={onCopy} />}
      {reach && <p className="note"><strong>Who can connect:</strong> {reach.who_can_connect}</p>}
      <details className="adv">
        <summary>Connect an app</summary>
        {status.examples.map((example) => (
          <div key={example.title}>
            <p className="note">{example.title}</p>
            <CopyLine text={example.command} label={`Copy: ${example.title}`} what="Command" onCopy={onCopy} block />
          </div>
        ))}
      </details>
      {firewall && (
        <details className="adv">
          <summary>Firewall</summary>
          <p className="note">{firewall.note}</p>
          <p className="note">{firewall.check}</p>
        </details>
      )}
    </>
  );
}

function CopyLine({ text, label, what, onCopy, block = false }: {
  text: string;
  label: string;
  what: string;
  onCopy: Copies;
  block?: boolean;
}) {
  return (
    <div className="copyline access-value">
      <span className={block ? 'mono access-command' : 'mono'}>{text}</span>
      <RowAct label={label} onClick={() => onCopy(text, what)}>
        <Copy className="i xs" aria-hidden="true" />
      </RowAct>
    </div>
  );
}

function Certificate({ certificate, busy, change, onCopy }: {
  certificate: NonNullable<NetworkEndpointStatus['certificate']>;
  busy: boolean;
  change: Change;
  onCopy: Copies;
}) {
  const [asking, setAsking] = useState(false);
  const [own, setOwn] = useState(false);
  return (
    <details className="adv" open={Boolean(certificate.problem)}>
      <summary>
        Certificate <span className="note">until {formatDay(certificate.expires_at)}</span>
      </summary>
      {certificate.problem && <p className="message error" role="alert">{certificate.problem}</p>}
      <p className="note">SHA-256 fingerprint. A client must show the same one.</p>
      <CopyLine text={certificate.fingerprint_sha256} label="Copy the fingerprint" what="Fingerprint" onCopy={onCopy} />
      {own ? (
        <OwnCertificate
          busy={busy}
          onCancel={() => setOwn(false)}
          onUse={async (pem, key) => {
            if (await change((api) => api.use_network_certificate({ certificate_pem: pem, private_key_pem: key }))) setOwn(false);
          }}
        />
      ) : (
        <div className="confirm-actions">
          <button type="button" className="btn" onClick={() => onCopy(certificate.pem, 'Certificate')}>Copy the certificate</button>
          <button type="button" className="btn quiet" disabled={busy} onClick={() => setAsking(true)}>Make a new one</button>
          <button type="button" className="btn quiet" disabled={busy} onClick={() => setOwn(true)}>Use your own</button>
        </div>
      )}
      <ConfirmationDialog
        isOpen={asking}
        title="Make a new certificate?"
        message="Clients that trust the current one stop connecting until you give them the new one."
        confirmLabel="Make a new one"
        isConfirming={busy}
        onCancel={() => setAsking(false)}
        onConfirm={() => {
          setAsking(false);
          void change((api) => api.create_network_certificate());
        }}
      />
    </details>
  );
}

function OwnCertificate({ busy, onUse, onCancel }: {
  busy: boolean;
  onUse: (certificate: string, key: string) => Promise<void>;
  onCancel: () => void;
}) {
  const [certificate, setCertificate] = useState('');
  const [key, setKey] = useState('');
  return (
    <form
      className="access-form"
      aria-label="Your own certificate"
      onSubmit={(event) => {
        event.preventDefault();
        void onUse(certificate, key);
      }}
    >
      <label>
        <span className="lbl">Certificate (PEM)</span>
        <textarea ref={takeFocus} className="input" required rows={4} spellCheck={false} value={certificate} onChange={(event) => setCertificate(event.target.value)} />
      </label>
      <label>
        <span className="lbl">Private key (PEM)</span>
        <textarea className="input" required rows={4} spellCheck={false} autoComplete="off" value={key} onChange={(event) => setKey(event.target.value)} />
      </label>
      <button type="submit" className="btn primary" disabled={busy || !certificate.trim() || !key.trim()}>Use it</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}
