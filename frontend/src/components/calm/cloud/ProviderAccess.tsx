import type { RemoteProviderView } from '@pumas/desktop-contract';
import type { useAccessPolicy } from '../../../hooks/useAccessPolicy';

/**
 * Whether the owner may use the provider's models (ADR 0018 section 6): this
 * app, and apps on this machine that send no key. Off until the owner says
 * so, because their requests cost money. Other callers are on the Access page.
 */
export function ProviderAccess({ provider, access }: {
  provider: RemoteProviderView;
  access: ReturnType<typeof useAccessPolicy>;
}) {
  const { policy, loadError, refusal, busy, change } = access;
  const grants = (policy?.grants ?? []).filter(({ principal }) => principal === 'owner');
  const grant = grants.find(({ selector }) => selector.kind === 'provider' && selector.provider === provider.id);
  const all = grants.some(({ selector }) => selector.kind === 'all_remote');
  const single = grants.filter(({ selector }) => selector.kind === 'model' && selector.model.startsWith(`${provider.id}:`)).length;
  const reason = refusal ?? loadError ?? policy?.unavailable_reason;
  const id = `cloud-${provider.id}-access`;
  const costs = provider.price_source === 'free' ? '' : ` ${provider.display_name} bills your account for what they use.`;
  const granted = all
    ? 'You allowed every cloud model on the Access page.'
    : !grant && single > 0
      ? `You allowed ${single === 1 ? 'one of them' : `${single} of them`} on the Access page. This allows all.`
      : 'Keys get their models on the Access page.';
  return (
    <section className="section" aria-label="Access">
      <div className="field">
        <span id={id}>
          Use its models here
          <small>For you, and for apps on this machine that send no key.{costs} {granted}</small>
        </span>
        <button
          type="button"
          className="switch"
          role="switch"
          aria-checked={all || Boolean(grant)}
          aria-labelledby={id}
          data-testid="cloud-allow-owner"
          disabled={!policy || all || Boolean(policy.unavailable_reason)}
          onClick={() => {
            // Disabling it while it saves would take the focus from it.
            if (busy) return;
            void change((api) => (grant
              ? api.remove_access_grant(grant.id)
              : api.set_access_grant({ principal: 'owner', selector: { kind: 'provider', provider: provider.id }, operations: null })));
          }}
        />
      </div>
      {reason && <p className="message error" role="alert">{reason}</p>}
    </section>
  );
}
