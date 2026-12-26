import { useCallback, useDeferredValue, useEffect, useMemo, useState } from 'react';
import { Check, ChevronRight, Search } from 'lucide-react';
import type {
  ConnectorCloudModel,
  ConnectorCloudProvider,
  ConnectorDescriptor,
  ConnectorPickedCloudModel,
  ConnectorPolicy,
} from '@pumas/desktop-contract';
import { useCallers } from '../../../hooks/useCallers';
import { useConnectorCloudModels } from '../../../hooks/useConnectorCloudModels';
import type { ConnectorCommand } from '../../../hooks/useConnectors';
import { ExternalLink } from '../../ui/ExternalLink';
import { Budgets } from '../budgets/Budgets';
import { RemoteBadge } from '../cloud/RemoteBadge';
import { money } from '../cloud/cloudText';
import { AliasInput } from './AliasInput';

/** Rows drawn at first and with each "Show more"; every model stays searchable. */
const PAGE = 50;
const SHARED = '';

interface CloudSharingProps {
  descriptor: ConnectorDescriptor;
  policy: ConnectorPolicy;
  busy: boolean;
  run: (command: ConnectorCommand) => Promise<boolean>;
}

/**
 * Cloud models that strangers may use at the owner's cost (ADR 0018 section
 * 6): what is shared, the budget it needs, and each provider's notice and
 * models. The backend decides what can be shared and gives every reason.
 */
export function CloudSharing({ descriptor, policy, busy, run }: CloudSharingProps) {
  const id = descriptor.id;
  const network = descriptor.network.display_name;
  const picked = useMemo(() => policy.picked_cloud_models ?? [], [policy.picked_cloud_models]);
  const { cloud, error, reload, accept } = useConnectorCloudModels(id, JSON.stringify(picked));
  const callers = useCallers();
  const providers = cloud?.providers ?? [];
  const names = useMemo(
    () => new Map((cloud?.providers ?? []).map((provider) => [provider.provider_id, provider.name])),
    [cloud],
  );
  /** Why the last change here was refused, and where it was made: a provider, or the shared models. */
  const [refused, setRefused] = useState<{ at: string; reason: string } | null>(null);
  const settings = JSON.stringify([picked, policy.allowed_endpoints]);
  useEffect(() => setRefused(null), [settings]);
  const setPicks = (next: { model_id: string; alias?: string }[], at = SHARED) => {
    let reason = 'The request did not reach the backend.';
    void run(async (api) => {
      const outcome = await api.set_connector_policy({ connector_id: id, picked_cloud_models: next });
      reason = outcome.reason ?? 'The backend refused without giving a reason.';
      return outcome;
    }).then((done) => setRefused(done ? null : { at, reason }));
  };
  const picks = picked.map(({ model_id, alias }) => ({ model_id, alias }));
  // Leaving a name field saves it, so models can be unticked while a change
  // runs. They leave the list together: a list for each would share the others
  // again.
  const [stopping, setStopping] = useState<ReadonlySet<string>>(new Set());
  useEffect(() => {
    if (stopping.size === 0 || busy) return;
    setStopping(new Set());
    setPicks(picks.filter((pick) => !stopping.has(pick.model_id)));
  });
  // A budget that was set or removed changes what can be shared.
  const onEditing = useCallback((editing: boolean) => {
    if (!editing) reload();
  }, [reload]);
  const canShare = providers.some((provider) => !provider.refused);

  return (
    <section className="section" aria-labelledby="connector-cloud-h" data-testid="connector-cloud">
      <div className="sec-h">
        <h2 id="connector-cloud-h">Shared cloud models</h2>
        <p>Strangers use them and you pay</p>
      </div>
      {error && <p className="message error" role="alert">{error}</p>}
      {refused?.at === SHARED && <p className="message error" role="alert">{refused.reason}</p>}
      {picked.length > 0 && (
        <ul className="list" data-testid="connector-cloud-picked">
          {picked.map((pick) => (
            <PickedRow
              key={pick.model_id}
              pick={pick}
              provider={names.get(pick.model_id.split(':', 1)[0] ?? '')}
              busy={busy}
              onAlias={(alias) => setPicks(picks.map((other) => (
                other.model_id === pick.model_id ? { model_id: pick.model_id, ...(alias && { alias }) } : other
              )))}
              stopping={stopping.has(pick.model_id)}
              onStop={(stop) => setStopping((current) => {
                const next = new Set(current);
                if (stop) next.add(pick.model_id);
                else next.delete(pick.model_id);
                return next;
              })}
            />
          ))}
        </ul>
      )}
      {cloud && providers.length === 0 && (
        <p className="note">Turn on a provider on the Cloud models page to share one of its models.</p>
      )}
      {(canShare || picked.length > 0) && (
        <div role="group" aria-label={`Budget of ${network}`} data-testid="connector-cloud-budget">
          <Budgets
            providers={names}
            callers={callers}
            principal={`plugin:${id}`}
            version={JSON.stringify(picked)}
            onEditing={onEditing}
            heading={(
              <>
                <h3 className="group-h">What {network} may spend</h3>
                <p className="note">
                  It needs a budget in US dollars of its own. A model leaves the network when its longest request no longer fits, and returns when the budget starts again.
                </p>
              </>
            )}
          />
        </div>
      )}
      {cloud && providers.map((provider) => (
        <Provider
          key={provider.provider_id}
          provider={provider}
          network={network}
          models={cloud.models.filter((model) => model.provider_id === provider.provider_id)}
          picked={picked}
          busy={busy}
          accept={accept}
          refusal={refused?.at === provider.provider_id ? refused.reason : null}
          onShare={(modelId) => setPicks([...picks, { model_id: modelId }], provider.provider_id)}
        />
      ))}
    </section>
  );
}

/** What one request can cost at most, as the backend counted it. */
function mostText(amount: string | null | undefined): string | null {
  return amount ? `Up to ${money(amount, 'USD')} per request` : null;
}

function PickedRow({ pick, provider, busy, stopping, onAlias, onStop }: {
  pick: ConnectorPickedCloudModel;
  provider: string | undefined;
  busy: boolean;
  stopping: boolean;
  onAlias: (alias: string) => void;
  onStop: (stop: boolean) => void;
}) {
  const { model_id: modelId, alias, offered, refusal } = pick;
  const detail = stopping ? 'Stopping…' : refusal?.reason ?? mostText(pick.most_per_request);
  return (
    <li className="li cloud-share" data-testid={`connector-cloud-pick-${modelId}`}>
      <label className="name pick">
        <input type="checkbox" checked={!stopping} onChange={(event) => onStop(!event.target.checked)} />
        <span>
          <span className="n1">{modelId}</span>
          {detail && <span className="n2">{detail}</span>}
        </span>
      </label>
      {provider ? <RemoteBadge provider={provider} /> : <span />}
      <span className={`served${offered ? ' on' : ''}`}>
        <i aria-hidden="true" />
        {offered ? 'Can be used' : 'Withdrawn'}
      </span>
      <AliasInput key={alias} modelId={modelId} alias={alias} busy={busy} onSave={onAlias} />
    </li>
  );
}

function Provider({ provider, network, models, picked, busy, refusal, accept, onShare }: {
  provider: ConnectorCloudProvider;
  network: string;
  models: readonly ConnectorCloudModel[];
  picked: readonly ConnectorPickedCloudModel[];
  busy: boolean;
  refusal: string | null;
  accept: (providerId: string, version: string) => Promise<string | null>;
  onShare: (modelId: string) => void;
}) {
  const { provider_id: id, name, notice, refused, budget_missing: budgetMissing } = provider;
  const [notAccepted, setNotAccepted] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const missing = notice.accepted ? budgetMissing : null;
  return (
    <div role="group" aria-label={name} data-testid={`connector-cloud-provider-${id}`}>
      <h3 className="group-h">{name}</h3>
      {refused ? (
        <p className="note" data-testid={`connector-cloud-refused-${id}`}>{refused}</p>
      ) : (
        <>
          {!notice.accepted && (
            <div className="panel cloud-notice" data-testid={`connector-cloud-notice-${id}`}>
              <ul className="notice-points">
                {notice.lines.map((line) => <li key={line}>{line}</li>)}
              </ul>
              <p className="cloud-notice-links">
                <ExternalLink href={notice.terms_url}>Terms of {name}</ExternalLink>
                <ExternalLink href={notice.privacy_policy_url}>Privacy</ExternalLink>
              </p>
              <button
                type="button"
                className="btn primary"
                disabled={saving}
                onClick={() => {
                  setSaving(true);
                  void accept(id, notice.version).then((reason) => {
                    setNotAccepted(reason);
                    setSaving(false);
                  });
                }}
              >
                <Check className="i sm" aria-hidden="true" />
                I accept this for {name} on {network}
              </button>
            </div>
          )}
          {(notAccepted ?? refusal) && <p className="message error" role="alert">{notAccepted ?? refusal}</p>}
          {missing && <p className="message warn" role="status" data-testid={`connector-cloud-missing-${id}`}>{missing}</p>}
          <Models
            name={name}
            models={models}
            picked={picked}
            // The backend refuses each of these too, with the same reason.
            blocked={!notice.accepted || Boolean(missing)}
            busy={busy}
            onShare={onShare}
          />
        </>
      )}
    </div>
  );
}

function Models({ name, models, picked, blocked, busy, onShare }: {
  name: string;
  models: readonly ConnectorCloudModel[];
  picked: readonly ConnectorPickedCloudModel[];
  blocked: boolean;
  busy: boolean;
  onShare: (modelId: string) => void;
}) {
  const [query, setQuery] = useState('');
  const [shown, setShown] = useState(PAGE);
  const [open, setOpen] = useState(false);
  const wanted = useDeferredValue(query.trim().toLowerCase());
  const matches = useMemo(() => {
    const shared = new Set(picked.map((pick) => pick.model_id));
    return models
      .filter((model) => !shared.has(model.model_id) && (!wanted
        || model.model_id.toLowerCase().includes(wanted)
        || Boolean(model.name?.toLowerCase().includes(wanted))))
      .sort((left, right) => Number(right.eligible) - Number(left.eligible));
  }, [models, picked, wanted]);
  const count = models.filter((model) => model.eligible).length;

  return (
    <details className="adv" onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>
        <span className="chev"><ChevronRight className="i sm" aria-hidden="true" /></span>
        Choose a model
        <span className="note">{count.toLocaleString('en-US')} of {models.length.toLocaleString('en-US')} can be shared</span>
      </summary>
      {open && (
        <>
          <label className="search cloud-share-search">
            <Search className="i sm" aria-hidden="true" />
            <input
              type="search"
              value={query}
              placeholder="Search"
              aria-label={`Search ${name} models to share`}
              onChange={(event) => {
                setQuery(event.target.value);
                setShown(PAGE);
              }}
            />
          </label>
          {matches.length === 0 && <p className="note" role="status">No model matches.</p>}
          <ul className="list">
            {matches.slice(0, shown).map((model) => (
              <li key={model.model_id} className="li cloud-share" data-testid={`connector-cloud-model-${model.model_id}`}>
                <span className="name">
                  <span className="n1">{model.name ?? model.model_id}</span>
                  <span className="n2">{model.refusal?.reason ?? mostText(model.most_per_request)}</span>
                </span>
                <button
                  type="button"
                  className="btn"
                  aria-label={`Share ${model.name ?? model.model_id}`}
                  disabled={busy || blocked || !model.eligible}
                  onClick={() => onShare(model.model_id)}
                >
                  Share
                </button>
              </li>
            ))}
          </ul>
          {matches.length > shown && (
            <button type="button" className="btn" onClick={() => setShown((rows) => rows + PAGE)}>
              Show more ({matches.length - shown} left)
            </button>
          )}
        </>
      )}
    </details>
  );
}
