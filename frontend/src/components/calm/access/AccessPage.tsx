import { useMemo, useRef, useState } from 'react';
import { Ban, Copy, KeyRound, Plug, Plus, RefreshCw, User, X } from 'lucide-react';
import type { RemoteProviderView } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import type { AccessGrant, AccessPolicyResponse, AccessPrincipal, EndpointKeyRecord } from '../../../types/api-access';
import { useAccessPolicy } from '../../../hooks/useAccessPolicy';
import { callersOf } from '../../../hooks/useCallers';
import { useRemoteProviders } from '../../../hooks/useRemoteProviders';
import { takeFocus } from '../../../utils/takeFocus';
import { ConfirmationDialog } from '../../ConfirmationDialog';
import { Tooltip } from '../../ui';
import { RowAct } from '../RowAct';
import { Budgets } from '../budgets/Budgets';
import { formatDay, isCloud, operationsText, selectorText } from './accessText';
import { AddGrant } from './AddGrant';
import { NetworkAccess } from './NetworkAccess';

interface AccessPageProps {
  libraryModels: readonly ModelInfo[];
  onCopy: (text: string, what: string) => void;
  onShowSharing: () => void;
}

type Change = ReturnType<typeof useAccessPolicy>['change'];

/** A key's value, held only until the owner puts it away. */
interface Issued {
  key: EndpointKeyRecord;
  value: string;
}

/**
 * Who may use the models this Pumas serves (ADR 0018 section 6): the owner,
 * each endpoint key and each plugin, with what it is granted. A projection of
 * the backend's policy; every refusal shows the backend's reason.
 */
export function AccessPage({ libraryModels, onCopy, onShowSharing }: AccessPageProps) {
  const { policy, loadError, refusal, busy, change } = useAccessPolicy();
  return (
    <div className="view" data-testid="access-view">
      <div className="view-head">
        <div>
          <h1>Access</h1>
          <p className="sub note">Who may use the models that Pumas serves</p>
        </div>
      </div>
      <div className="page-notes">
        {loadError && <p className="message error" role="alert">{loadError}</p>}
        {policy?.unavailable_reason && (
          <p className="message error" role="alert" data-testid="access-unavailable">{policy.unavailable_reason}</p>
        )}
        {refusal && <p className="message error" role="alert" data-testid="access-refusal">{refusal}</p>}
      </div>
      {policy ? (
        <Policy
          policy={policy}
          libraryModels={libraryModels}
          busy={busy || Boolean(policy.unavailable_reason)}
          change={change}
          onCopy={onCopy}
          onShowSharing={onShowSharing}
        />
      ) : (
        !loadError && <p className="note" role="status">Loading…</p>
      )}
      <NetworkAccess onCopy={onCopy} />
    </div>
  );
}

interface PolicyProps extends AccessPageProps {
  policy: AccessPolicyResponse;
  busy: boolean;
  change: Change;
}

function Policy({ policy, libraryModels, busy, change, onCopy, onShowSharing }: PolicyProps) {
  const { providers } = useRemoteProviders();
  const cloudNames = useMemo(() => new Map((providers ?? []).map((provider) => [provider.id, provider.display_name])), [providers]);
  const callers = useMemo(() => callersOf(policy), [policy]);
  const [making, setMaking] = useState(false);
  const [issued, setIssued] = useState<Issued | null>(null);
  // One value at a time: making another would take this one away unseen.
  const makesKeys = !busy && !issued;
  // Takes focus when what had it is gone: a key put away, or a revoked row.
  const keysHeading = useRef<HTMLHeadingElement>(null);
  const models = useMemo(() => new Map(libraryModels.map((model) => [model.id, model])), [libraryModels]);
  const keys = new Map(policy.keys.map((key) => [`endpoint_key:${key.id}`, key]));
  const revoked = policy.keys.filter((key) => key.revoked_at);
  const owner = policy.principals.filter(({ principal }) => principal === 'owner');
  const keyHolders = policy.principals.filter(({ principal }) => keys.has(principal));
  const plugins = policy.principals.filter(({ principal }) => principal !== 'owner' && !keys.has(principal));

  /** Shows a value as soon as it is there: it comes only once. */
  const show = <Answer extends { key?: EndpointKeyRecord | null; value?: string | null }>(answer: Answer): Answer => {
    if (answer.key && answer.value) setIssued({ key: answer.key, value: answer.value });
    return answer;
  };
  const row = (principal: AccessPrincipal) => {
    const key = keys.get(principal.principal);
    return (
      <PrincipalRow
        key={principal.principal}
        principal={principal}
        endpointKey={key}
        grants={policy.grants.filter((grant) => grant.principal === principal.principal)}
        operations={policy.operations}
        libraryModels={libraryModels}
        models={models}
        cloud={(providers ?? []).filter((provider) => provider.enabled)}
        cloudNames={cloudNames}
        callers={callers}
        busy={busy}
        canReplace={makesKeys}
        change={change}
        onShowSharing={onShowSharing}
        onRotate={async (id) => {
          await change(async (api) => show(await api.rotate_endpoint_key(id)));
        }}
        onRevoke={async (id) => {
          if (!(await change((api) => api.revoke_endpoint_key(id)))) return;
          setIssued((shown) => (shown?.key.id === id ? null : shown));
          keysHeading.current?.focus();
        }}
      />
    );
  };

  return (
    <>
      <section className="section" aria-labelledby="access-owner-h">
        <div className="sec-h">
          <h2 id="access-owner-h">This machine</h2>
          <p>Pumas itself and apps that send no key</p>
        </div>
        <ul className="list">{owner.map(row)}</ul>
        <div className="field">
          <span id="access-require-key">
            Refuse apps that send no key
            <small>Pumas itself keeps working</small>
          </span>
          <button
            type="button"
            className="switch"
            role="switch"
            aria-checked={policy.require_endpoint_key}
            aria-labelledby="access-require-key"
            disabled={Boolean(policy.unavailable_reason)}
            onClick={() => {
              // Disabling it while it saves would take the focus from it.
              if (!busy) void change((api) => api.set_access_settings({ require_endpoint_key: !policy.require_endpoint_key }));
            }}
          />
        </div>
      </section>

      <section className="section" aria-labelledby="access-keys-h">
        <div className="sec-h">
          <h2 id="access-keys-h" ref={keysHeading} tabIndex={-1}>Endpoint keys</h2>
          <p>For apps and people that should use only some models</p>
          <div className="end">
            <button type="button" className="btn" disabled={!makesKeys || making} onClick={() => setMaking(true)}>
              <Plus className="i sm" aria-hidden="true" />
              New key
            </button>
          </div>
        </div>
        {making && (
          <NewKey
            busy={!makesKeys}
            onCancel={() => setMaking(false)}
            onCreate={async (label, user) => {
              if (await change(async (api) => show(await api.create_endpoint_key(label, user)))) setMaking(false);
            }}
          />
        )}
        {issued && (
          <div ref={takeFocus} tabIndex={-1} className="confirm" role="group" aria-label={`Key for ${issued.key.label}`} data-testid="access-issued">
            <strong>{issued.key.label}: copy the key now</strong>
            <span className="note">Pumas does not show it again. Apps send it as their OpenAI API key.</span>
            <div className="copyline access-value">
              <span className="mono">{issued.value}</span>
              <RowAct label="Copy the key" onClick={() => onCopy(issued.value, 'Key')}>
                <Copy className="i xs" aria-hidden="true" />
              </RowAct>
            </div>
            <div className="confirm-actions">
              <button
                type="button"
                className="btn"
                onClick={() => {
                  setIssued(null);
                  keysHeading.current?.focus();
                }}
              >
                Done
              </button>
            </div>
          </div>
        )}
        {keyHolders.length > 0 ? (
          <ul className="list">{keyHolders.map(row)}</ul>
        ) : (
          !making && <p className="note">No keys.</p>
        )}
        {revoked.length > 0 && (
          <details className="adv">
            <summary>
              Revoked <span className="note">{revoked.length}</span>
            </summary>
            <ul className="list">
              {revoked.map((key) => (
                <li key={key.id} className="li">
                  <KeyRound className="i sm" aria-hidden="true" />
                  <span className="name">
                    <span className="n1">{key.label}</span>
                    <span className="n2">
                      {[key.user, key.revoked_at && `revoked ${formatDay(key.revoked_at)}`].filter(Boolean).join(' · ')}
                    </span>
                  </span>
                </li>
              ))}
            </ul>
          </details>
        )}
      </section>

      {plugins.length > 0 && (
        <section className="section" aria-labelledby="access-plugins-h">
          <div className="sec-h">
            <h2 id="access-plugins-h">Plugins</h2>
          </div>
          <ul className="list">{plugins.map(row)}</ul>
        </section>
      )}
    </>
  );
}

function NewKey({ busy, onCreate, onCancel }: {
  busy: boolean;
  onCreate: (label: string, user: string | undefined) => Promise<void>;
  onCancel: () => void;
}) {
  const [label, setLabel] = useState('');
  const [user, setUser] = useState('');
  return (
    <form
      className="access-form"
      aria-label="New key"
      onSubmit={(event) => {
        event.preventDefault();
        void onCreate(label.trim(), user.trim() || undefined);
      }}
    >
      <label>
        <span className="lbl">Name</span>
        <input ref={takeFocus} className="input" required value={label} onChange={(event) => setLabel(event.target.value)} placeholder="Laptop" />
      </label>
      <label>
        <span className="lbl">Who uses it (optional)</span>
        <input className="input" value={user} onChange={(event) => setUser(event.target.value)} />
      </label>
      <button type="submit" className="btn primary" disabled={busy || !label.trim()}>Make key</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}

interface PrincipalRowProps {
  principal: AccessPrincipal;
  endpointKey: EndpointKeyRecord | undefined;
  grants: readonly AccessGrant[];
  operations: readonly string[];
  libraryModels: readonly ModelInfo[];
  models: ReadonlyMap<string, ModelInfo>;
  /** The cloud providers that are on. */
  cloud: readonly RemoteProviderView[];
  cloudNames: ReadonlyMap<string, string>;
  callers: ReturnType<typeof callersOf>;
  busy: boolean;
  canReplace: boolean;
  change: Change;
  onShowSharing: () => void;
  onRotate: (keyId: string) => Promise<void>;
  onRevoke: (keyId: string) => Promise<void>;
}

/** One principal: its name, what it is granted, and what can be changed. */
function PrincipalRow({
  principal, endpointKey, grants, operations, libraryModels, models, cloud, cloudNames, callers, busy, canReplace, change, onShowSharing, onRotate, onRevoke,
}: PrincipalRowProps) {
  const [adding, setAdding] = useState(false);
  const [pickingCloud, setPickingCloud] = useState(false);
  const [budgetOpen, setBudgetOpen] = useState(false);
  const stopAdding = () => {
    setAdding(false);
    setPickingCloud(false);
  };
  const [asking, setAsking] = useState<'rotate' | 'revoke' | null>(null);
  // Takes focus when the grant that had it is gone.
  const granted = useRef<HTMLUListElement>(null);
  const isOwner = principal.principal === 'owner';
  const Icon = isOwner ? User : endpointKey ? KeyRound : Plug;
  const detail = endpointKey
    ? [
        endpointKey.user,
        endpointKey.rotated_at ? `replaced ${formatDay(endpointKey.rotated_at)}` : `made ${formatDay(endpointKey.created_at)}`,
      ].filter(Boolean).join(' · ')
    : null;

  return (
    <li className="access-row" aria-label={principal.name} data-testid={`access-${principal.principal}`}>
      <Icon className="i sm" aria-hidden="true" />
      <div className="access-main">
        <span className="name">
          <span className="n1">{principal.name}</span>
          {detail && <span className="n2">{detail}</span>}
        </span>
        <ul ref={granted} tabIndex={-1} className="chips" aria-label={`What ${principal.name} may use`}>
          {grants.length === 0 && <li className="none">No models</li>}
          {grants.map((grant) => (
            <GrantChip
              key={grant.id}
              grant={grant}
              name={selectorText(grant.selector, models, cloudNames)}
              removable={!grant.built_in && !principal.shares_by_name}
              busy={busy}
              onRemove={async () => {
                if (await change((api) => api.remove_access_grant(grant.id))) granted.current?.focus();
              }}
            />
          ))}
        </ul>
        {adding && (
          <AddGrant
            name={principal.name}
            operations={operations}
            grants={grants}
            libraryModels={libraryModels}
            cloud={cloud}
            onlyCloud={isOwner}
            busy={busy}
            budgetOpen={budgetOpen}
            onPickCloud={setPickingCloud}
            onCancel={stopAdding}
            onAdd={async (selector, chosen) => {
              const answer = await change((api) =>
                api.set_access_grant({ principal: principal.principal, selector, operations: chosen }),
              );
              if (answer) stopAdding();
            }}
          />
        )}
        {!principal.shares_by_name && (pickingCloud || budgetOpen || grants.some((grant) => isCloud(grant.selector, cloudNames))) && (
          <div role="group" aria-label={`Budgets of ${principal.name}`}>
            <span className="lbl">{isOwner ? 'Budgets for cloud models. You and apps that send no key may use them without one.' : 'Budgets for cloud models. They are refused without one that covers this caller.'}</span>
            <Budgets providers={cloudNames} callers={callers} principal={principal.principal} onEditing={setBudgetOpen} />
          </div>
        )}
      </div>
      <div className="actions">
        {principal.shares_by_name && cloud.length > 0 && <span className="note">Cloud models cannot be shared yet</span>}
        {principal.shares_by_name ? (
          <button type="button" className="btn quiet" onClick={onShowSharing}>Choose in Sharing</button>
        ) : (
          (!isOwner || cloud.length > 0) && (
            <RowAct label={`Let ${principal.name} use a model`} disabled={busy || adding} onClick={() => setAdding(true)}>
              <Plus className="i sm" aria-hidden="true" />
            </RowAct>
          )
        )}
        {endpointKey && (
          <>
            <RowAct label={`Replace the key of ${principal.name}`} disabled={!canReplace} onClick={() => setAsking('rotate')}>
              <RefreshCw className="i sm" aria-hidden="true" />
            </RowAct>
            <RowAct label={`Revoke ${principal.name}`} disabled={busy} onClick={() => setAsking('revoke')}>
              <Ban className="i sm" aria-hidden="true" />
            </RowAct>
            <ConfirmationDialog
              isOpen={asking !== null}
              title={asking === 'rotate' ? `Replace the key of ${principal.name}?` : `Revoke ${principal.name}?`}
              message={
                asking === 'rotate'
                  ? 'The current key stops working at once. You get a new one with the same access.'
                  : 'Its key stops working at once, for good. Its usage records stay.'
              }
              confirmLabel={asking === 'rotate' ? 'Replace' : 'Revoke'}
              isConfirming={busy}
              onCancel={() => setAsking(null)}
              onConfirm={() => {
                setAsking(null);
                void (asking === 'rotate' ? onRotate(endpointKey.id) : onRevoke(endpointKey.id));
              }}
            />
          </>
        )}
      </div>
    </li>
  );
}

function GrantChip({ grant, name, removable, busy, onRemove }: {
  grant: AccessGrant;
  name: string;
  removable: boolean;
  busy: boolean;
  onRemove: () => Promise<void>;
}) {
  const operations = operationsText(grant.operations);
  return (
    <li className="grant">
      <span>{name}</span>
      {grant.alias && grant.alias !== name && <span className="note">as {grant.alias}</span>}
      {operations && <span className="note">{operations}</span>}
      {removable && (
        <Tooltip content="Take back">
          <button type="button" aria-label={`Take back ${name}`} disabled={busy} onClick={() => void onRemove()}>
            <X className="i xs" aria-hidden="true" />
          </button>
        </Tooltip>
      )}
    </li>
  );
}
