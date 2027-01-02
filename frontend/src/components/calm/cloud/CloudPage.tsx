import { useCallback, useMemo, useState } from 'react';
import { Banknote, Clock, Layers, Power, RefreshCw } from 'lucide-react';
import type { RemoteProviderView } from '@pumas/desktop-contract';
import { useAccessPolicy } from '../../../hooks/useAccessPolicy';
import { useCallers } from '../../../hooks/useCallers';
import { useRemoteProviders, type ProviderChange } from '../../../hooks/useRemoteProviders';
import { ExternalLink } from '../../ui/ExternalLink';
import { Tooltip } from '../../ui';
import { EngineGlyph, hueStyle, type EngineState } from '../EngineGlyph';
import { Fact } from '../Fact';
import { PageHead } from '../PageHead';
import { themedImageSrc } from '../engines';
import type { ResolvedTheme } from '../useThemePreference';
import { Budgets } from '../budgets/Budgets';
import { FormResult, RefusalKeeper, useAction } from './FormResult';
import { ProviderCatalog } from './ProviderCatalog';
import { ProviderAccess } from './ProviderAccess';
import { ProviderKey, ProviderNotice, ProviderSettings } from './ProviderSetup';
import { ageText, sourceText, stateText } from './cloudText';

/**
 * Cloud models: one page per remote provider (ADR 0018). A projection of the
 * backend's settings, state and catalog; every refusal shows its reason.
 */
export function CloudPage({ theme }: { theme: ResolvedTheme }) {
  const { providers, loadError, busy, refreshing, change, refresh } = useRemoteProviders();
  const [chosen, setChosen] = useState<string | null>(null);
  const selected = providers?.find((provider) => provider.id === chosen) ?? providers?.[0];
  // Chosen once: a provider that is turned on or off later moves no page.
  if (chosen === null && selected) {
    setChosen((providers?.find((provider) => provider.enabled) ?? selected).id);
  }

  return (
    <div className="view" data-testid="cloud-view">
      {loadError && <p className="message error" role="alert">{loadError}</p>}
      {providers === null ? (
        <p className="note" role="status">Loading…</p>
      ) : !selected ? (
        !loadError && <p className="note">No cloud providers are registered.</p>
      ) : (
        <RefusalKeeper>
          <div className="filters" role="group" aria-label="Cloud providers">
            {providers.map((provider) => (
              <button
                key={provider.id}
                type="button"
                className="chip"
                aria-pressed={provider.id === selected.id}
                data-testid={`cloud-pick-${provider.id}`}
                onClick={() => setChosen(provider.id)}
              >
                {provider.status?.state === 'reachable' && <i className="live" aria-hidden="true" />}
                {provider.display_name}
                <span className="n">{provider.status ? stateText(provider.status) : 'Off'}</span>
              </button>
            ))}
          </div>
          <ProviderPage
            key={selected.id}
            provider={selected}
            busy={busy.has(selected.id)}
            refreshing={selected.refreshing || refreshing.has(selected.id)}
            change={change}
            refresh={refresh}
            theme={theme}
          />
        </RefusalKeeper>
      )}
    </div>
  );
}

interface PageProps {
  provider: RemoteProviderView;
  busy: boolean;
  refreshing: boolean;
  change: (providerId: string, wanted: ProviderChange) => Promise<string | null>;
  refresh: (providerId: string) => Promise<string | null>;
  theme: ResolvedTheme;
}

function ringState(provider: RemoteProviderView): EngineState {
  if (!provider.status) return 'stopped';
  if (provider.refreshing) return 'starting';
  return provider.status.state === 'reachable' ? 'running' : 'error';
}

function ProviderPage({ provider, busy, refreshing, change: changeProvider, refresh, theme }: PageProps) {
  const { id, status } = provider;
  const access = useAccessPolicy();
  // How many answers the owner tried here: each can use up a budget.
  const [tried, setTried] = useState(0);
  const onTried = useCallback(() => setTried((count) => count + 1), []);
  const change = useCallback((wanted: ProviderChange) => changeProvider(id, wanted), [changeProvider, id]);
  // The buttons of the page head; every form shows its own result.
  const head = useAction(`${id}/head`, useCallback(
    (wanted: ProviderChange | 'refresh') => (wanted === 'refresh' ? refresh(id) : change(wanted)),
    [change, refresh, id],
  ));
  const glyph = (
    <EngineGlyph
      provider={provider.id}
      iconSrc={themedImageSrc(provider.image, provider.image_dark, theme)}
      label={provider.display_name}
      state={ringState(provider)}
    />
  );
  return (
    <article data-testid={`cloud-${provider.id}`} aria-label={provider.display_name} style={hueStyle(provider.id)}>
      <PageHead
        glyph={provider.image_credit ? (
          <Tooltip content={provider.image_credit}>
            <span role="img" aria-label={provider.image_credit}>{glyph}</span>
          </Tooltip>
        ) : glyph}
        title={provider.display_name}
        on={status?.state === 'reachable'}
        statusTestId="cloud-state"
        status={provider.refreshing ? 'Reading models…' : status ? stateText(status) : 'Off'}
        actions={status ? (
          <>
            <button
              type="button"
              className="btn quiet"
              data-testid="cloud-turn-off"
              disabled={busy}
              onClick={() => void head.run({ enabled: false })}
            >
              Turn off
            </button>
            <button
              type="button"
              className="btn"
              data-testid="cloud-refresh"
              disabled={busy || refreshing}
              onClick={() => void head.run('refresh')}
            >
              <RefreshCw className="i sm" aria-hidden="true" />
              Refresh
            </button>
          </>
        ) : provider.notice.accepted && !provider.unavailable_reason && (
          <button
            type="button"
            className="btn primary"
            data-testid="cloud-turn-on"
            disabled={busy}
            onClick={() => void head.run({ enabled: true })}
          >
            <Power className="i sm" aria-hidden="true" />
            Turn on
          </button>
        )}
      />
      <p className="meta-row">
        <span>{provider.description}</span>
        <ExternalLink href={provider.notice.terms_url}>Terms</ExternalLink>
        <ExternalLink href={provider.notice.privacy_policy_url}>Privacy</ExternalLink>
      </p>
      <div className="page-notes">
        {provider.unavailable_reason && <p className="message error" role="alert">{provider.unavailable_reason}</p>}
        <FormResult action={head} />
        {status?.reason && (
          <p className="message warn" role="status" data-testid="cloud-state-reason">
            <span>{status.reason}</span>
            {status.retry_at && <span className="note">Try again after {new Date(status.retry_at).toLocaleString()}</span>}
          </p>
        )}
        {status && provider.catalog_failure && provider.catalog_failure.reason !== status.reason && (
          <p className="message warn" role="status" data-testid="cloud-catalog-failure">
            The model list could not be read in full: {provider.catalog_failure.reason}
          </p>
        )}
        {status && provider.pricing_failure && (
          <p className="message warn" role="status" data-testid="cloud-pricing-failure">
            Some prices could not be read: {provider.pricing_failure.reason}
          </p>
        )}
      </div>
      {!provider.unavailable_reason && (
        <>
          {!provider.notice.accepted && <ProviderNotice provider={provider} busy={busy} change={change} />}
          {status && <ProviderFacts provider={provider} />}
          <ProviderKey provider={provider} busy={busy} change={change} />
          {status && <ProviderAccess provider={provider} access={access} />}
          {status && <ProviderBudgets provider={provider} tried={tried} />}
          {status && <ProviderCatalog provider={provider} change={change} busy={busy} access={JSON.stringify(access.policy?.grants)} onTried={onTried} />}
          <ProviderSettings provider={provider} busy={busy} change={change} />
        </>
      )}
    </article>
  );
}

function ProviderBudgets({ provider, tried }: { provider: RemoteProviderView; tried: number }) {
  const callers = useCallers();
  const providers = useMemo(() => new Map([[provider.id, provider.display_name]]), [provider.id, provider.display_name]);
  return (
    <section className="section" aria-labelledby="cloud-budgets-h">
      <div className="sec-h">
        <h2 id="cloud-budgets-h">Budgets</h2>
        <p>A request that could pass one is refused before it is sent</p>
      </div>
      <Budgets providers={providers} callers={callers} provider={provider.id} version={JSON.stringify([provider.status, tried])} />
    </section>
  );
}

function ProviderFacts({ provider }: { provider: RemoteProviderView }) {
  const readAt = provider.catalog_observed_at;
  return (
    <dl className="facts" data-testid="cloud-facts">
      <Fact icon={<Layers className="i xs" aria-hidden="true" />} label="Models">{provider.model_count}</Fact>
      <Fact icon={<Banknote className="i xs" aria-hidden="true" />} label="With a price">
        {provider.priced_model_count}
        <span className="note">
          {provider.price_source_url ? (
            <ExternalLink href={provider.price_source_url}>{sourceText(provider.price_source)}</ExternalLink>
          ) : sourceText(provider.price_source)}
        </span>
      </Fact>
      <Fact icon={<Clock className="i xs" aria-hidden="true" />} label="Last read" testId="cloud-last-read">
        {readAt ? (
          <Tooltip content={new Date(readAt).toLocaleString()}>
            <time dateTime={readAt}>{ageText(readAt)}</time>
          </Tooltip>
        ) : <span className="note">Not yet</span>}
      </Fact>
    </dl>
  );
}
