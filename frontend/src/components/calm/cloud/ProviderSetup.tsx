import { useState } from 'react';
import { Check, ChevronRight, KeyRound } from 'lucide-react';
import type { RemoteProviderView } from '@pumas/desktop-contract';
import type { ProviderChange } from '../../../hooks/useRemoteProviders';
import { ExternalLink } from '../../ui/ExternalLink';
import { FormResult, useAction } from './FormResult';

interface SetupProps {
  provider: RemoteProviderView;
  busy: boolean;
  /** Resolves to the backend's reason for refusing, or `null`. */
  change: (wanted: ProviderChange) => Promise<string | null>;
}

/** What the owner accepts before Pumas contacts the provider. */
export function ProviderNotice({ provider, busy, change }: SetupProps) {
  const accept = useAction(`${provider.id}/accept`, change);
  return (
    <section className="section panel" aria-labelledby="cloud-notice-h" data-testid="cloud-notice">
      <div className="sec-h">
        <h2 id="cloud-notice-h">Before you turn on {provider.display_name}</h2>
      </div>
      <ul className="notice-points">
        {provider.notice.lines.map((line) => <li key={line}>{line}</li>)}
      </ul>
      <button
        type="button"
        className="btn primary"
        style={{ marginTop: 14 }}
        data-testid="cloud-accept"
        disabled={busy}
        onClick={() => void accept.run({ accept_notice: provider.notice.version, enabled: true })}
      >
        <Check className="i sm" aria-hidden="true" />
        I understand, turn it on
      </button>
      <FormResult action={accept} />
    </section>
  );
}

/** The API key: where it comes from, and a field that is emptied once saved. */
export function ProviderKey({ provider, busy, change }: SetupProps) {
  const [key, setKey] = useState('');
  const action = useAction(`${provider.id}/key`, change);
  const { credential } = provider;
  const isSaved = Boolean(credential.saved_for);
  const cannotSave = credential.store_unavailable_reason;
  return (
    <section className="section" aria-labelledby="cloud-key-h" data-testid="cloud-key">
      <div className="sec-h">
        <h2 id="cloud-key-h">API key</h2>
        <p data-testid="cloud-key-source">
          {credential.source === 'saved'
            ? 'Saved in this computer’s keychain'
            : credential.source === 'environment'
              ? `Read from ${credential.env ?? 'the environment'}`
              : credential.reason ?? 'None'}
        </p>
      </div>
      {cannotSave ? (
        <p className="message warn" role="status">{cannotSave}</p>
      ) : (
        <form
          className="enrol-row"
          onSubmit={(event) => {
            event.preventDefault();
            void action.run({ api_key: key.trim() }, 'Saved.').then((saved) => {
              if (saved) setKey('');
            });
          }}
        >
          <label className="enrol-code">
            <span className="lbl">{isSaved ? 'Replace the key' : 'Your key'}</span>
            <input
              className="input"
              type="password"
              autoComplete="off"
              spellCheck={false}
              value={key}
              data-testid="cloud-key-input"
              onChange={(event) => {
                setKey(event.target.value);
                action.edited();
              }}
            />
          </label>
          <button type="submit" className="btn" data-testid="cloud-key-save" disabled={busy || !key.trim()}>
            <KeyRound className="i sm" aria-hidden="true" />
            Save
          </button>
          {isSaved && (
            <button
              type="button"
              className="btn quiet"
              data-testid="cloud-key-remove"
              disabled={busy}
              onClick={() => void action.run({ remove_api_key: true }, 'Removed.')}
            >
              Remove
            </button>
          )}
        </form>
      )}
      <FormResult action={action} />
      {provider.keys_url && (
        <p className="note" style={{ margin: '8px 0 0' }}>
          <ExternalLink href={provider.keys_url}>Get a key from {provider.display_name}</ExternalLink>
        </p>
      )}
    </section>
  );
}

/** The gateway, how often to read, and the provider's own data choices. */
export function ProviderSettings({ provider, busy, change }: SetupProps) {
  const [address, setAddress] = useState(provider.base_url);
  const [minutes, setMinutes] = useState(String(Math.round(provider.refresh_interval_seconds / 60)));
  const toAddress = useAction(`${provider.id}/address`, change);
  const toInterval = useAction(`${provider.id}/interval`, change);
  const toControls = useAction(`${provider.id}/controls`, change);
  const id = `cloud-${provider.id}`;
  const interval = Number(minutes);
  return (
    <details className="adv section" data-testid="cloud-settings">
      <summary>
        <span className="chev"><ChevronRight className="i sm" aria-hidden="true" /></span>
        Settings
      </summary>
      {provider.base_url_editable && (
        <form
          className="field"
          onSubmit={(event) => {
            event.preventDefault();
            const wanted = address.trim();
            void toAddress.run({ base_url: wanted && wanted !== provider.default_base_url ? wanted : null }, 'Saved.');
          }}
        >
          <label htmlFor={`${id}-address`}>
            Gateway address
            <small>The key is sent only here. Another address needs its key entered again.</small>
          </label>
          <span className="enrol-row">
            <input
              id={`${id}-address`}
              className="input"
              value={address}
              placeholder={provider.default_base_url}
              data-testid="cloud-address"
              onChange={(event) => {
                setAddress(event.target.value);
                toAddress.edited();
              }}
            />
            <button type="submit" className="btn" disabled={busy || address.trim() === provider.base_url}>Save</button>
          </span>
          <FormResult action={toAddress} />
        </form>
      )}
      <form
        className="field"
        onSubmit={(event) => {
          event.preventDefault();
          void toInterval.run({ refresh_interval_seconds: minutes.trim() ? interval * 60 : null }, 'Saved.');
        }}
      >
        <label htmlFor={`${id}-interval`}>
          Read models and prices every
          <small>In minutes. Empty: every {Math.round(provider.default_refresh_interval_seconds / 60)}.</small>
        </label>
        <span className="enrol-row">
          <input
            id={`${id}-interval`}
            className="input"
            inputMode="numeric"
            value={minutes}
            data-testid="cloud-interval"
            onChange={(event) => {
              setMinutes(event.target.value);
              toInterval.edited();
            }}
          />
          <button
            type="submit"
            className="btn"
            data-testid="cloud-interval-save"
            disabled={busy || (minutes.trim() !== '' && !Number.isSafeInteger(interval))}
          >
            Save
          </button>
        </span>
        <FormResult action={toInterval} />
      </form>
      {provider.data_controls.map((control) => (
        <div className="field" key={control.id}>
          <label htmlFor={`${id}-${control.id}`}>
            {control.label}
            {control.help && <small>{control.help}</small>}
          </label>
          <select
            id={`${id}-${control.id}`}
            className="input"
            value={control.selected ?? ''}
            disabled={busy}
            onChange={(event) => void toControls.run({ data_controls: { [control.id]: event.target.value || null } }, 'Saved.')}
          >
            <option value="">Provider’s default</option>
            {control.options.map((option) => <option key={option.id} value={option.id}>{option.label}</option>)}
          </select>
        </div>
      ))}
      {provider.data_controls.length > 0 && <FormResult action={toControls} />}
    </details>
  );
}
