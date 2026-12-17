import { useState } from 'react';
import type { ConnectorDescriptor, ConnectorPolicy as Policy } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import type { ConnectorCommand } from '../../../hooks/useConnectors';
import { KindIcon } from '../kinds';

type Run = (command: ConnectorCommand) => Promise<boolean>;

interface PolicyProps {
  descriptor: ConnectorDescriptor;
  policy: Policy;
  libraryModels: readonly ModelInfo[];
  busy: boolean;
  run: Run;
}

type Pick = { model_id: string; alias?: string };
type PolicyChange = { picked_models?: Pick[]; allowed_endpoints?: string[]; allow_tools?: boolean; vouched_only?: boolean };

function picksOf(policy: Policy): Pick[] {
  return policy.picked_models.map((pick) => ({ model_id: pick.model_id, alias: pick.alias || undefined }));
}

function AliasInput({ modelId, alias, onSave }: { modelId: string; alias: string; onSave: (alias: string) => void }) {
  const [draft, setDraft] = useState(alias);
  return (
    <input
      className="input"
      style={{ width: 150 }}
      aria-label={`Name shared as for ${modelId}`}
      data-testid={`connector-alias-${modelId}`}
      placeholder="Name on the network"
      value={draft}
      onChange={(event) => setDraft(event.target.value)}
      onBlur={() => {
        if (draft.trim() !== alias) onSave(draft.trim());
      }}
    />
  );
}

/** Model picks, endpoint picks and network controls. Eligibility is the backend's. */
export function ConnectorPolicy({ descriptor, policy, libraryModels, busy, run }: PolicyProps) {
  const id = descriptor.id;
  const setPolicy = (change: PolicyChange) =>
    run((api) => api.set_connector_policy({ connector_id: id, ...change }));
  const picked = new Map(policy.picked_models.map((pick) => [pick.model_id, pick]));
  const names = new Map(libraryModels.map((model) => [model.id, model]));
  // The backend's model list decides what can be picked; the library only names them.
  // A pick the backend no longer lists stays visible so it can be dropped.
  const rows = [
    ...policy.models,
    ...policy.picked_models
      .filter((pick) => !policy.models.some((row) => row.model_id === pick.model_id))
      .map((pick) => ({ model_id: pick.model_id, eligible: false, reason: 'No longer listed by the backend.' })),
  ];

  const togglePick = (modelId: string) => {
    const current = picksOf(policy);
    const next = picked.has(modelId)
      ? current.filter((pick) => pick.model_id !== modelId)
      : [...current, { model_id: modelId }];
    void setPolicy({ picked_models: next });
  };
  const saveAlias = (modelId: string, alias: string) => {
    void setPolicy({
      picked_models: picksOf(policy).map((pick) => (pick.model_id === modelId ? { model_id: modelId, alias: alias || undefined } : pick)),
    });
  };
  const toggleEndpoint = (endpoint: string) => {
    const allowed = policy.allowed_endpoints.includes(endpoint)
      ? policy.allowed_endpoints.filter((item) => item !== endpoint)
      : [...policy.allowed_endpoints, endpoint];
    void setPolicy({ allowed_endpoints: allowed });
  };

  return (
    <>
      <section className="section" aria-labelledby="connector-models-h" data-testid="connector-models">
        <div className="sec-h">
          <h2 id="connector-models-h">Shared models</h2>
          <p>Models this connector can share; a pick is offered only while a preset serves it, and sharing never loads anything</p>
        </div>
        <ul className="list">
          {rows.map(({ model_id: modelId, eligible, reason }) => {
            const model = names.get(modelId);
            const pick = picked.get(modelId);
            return (
              <li key={modelId} className="li" data-testid={`connector-model-row-${modelId}`}>
                {model ? <KindIcon category={model.category} /> : <span />}
                <label className="name" style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                  <input
                    type="checkbox"
                    data-testid={`connector-model-${modelId}`}
                    checked={Boolean(pick)}
                    disabled={busy || (!eligible && !pick)}
                    onChange={() => togglePick(modelId)}
                  />
                  <span>
                    <span className="n1">{model?.name ?? modelId}</span>
                    {!eligible && (
                      <span className="n2" data-testid={`connector-model-reason-${modelId}`}>
                        {reason ?? 'Not available'}
                      </span>
                    )}
                    {pick && (
                      <span className="n2" data-testid={`connector-model-served-${modelId}`}>
                        {pick.served ? 'Served now: offered to the network' : 'Not served now: not offered'}
                      </span>
                    )}
                  </span>
                </label>
                {pick ? <AliasInput key={pick.alias} modelId={modelId} alias={pick.alias} onSave={(alias) => saveAlias(modelId, alias)} /> : <span />}
                <span />
              </li>
            );
          })}
        </ul>
      </section>

      <section className="section" aria-labelledby="connector-endpoints-h" data-testid="connector-endpoints">
        <div className="sec-h">
          <h2 id="connector-endpoints-h">What strangers may ask for</h2>
        </div>
        <ul className="list">
          {policy.endpoints.map((row) => (
            <li key={row.endpoint} className="li" data-testid={`connector-endpoint-row-${row.endpoint}`}>
              <span />
              <label className="name" style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                <input
                  type="checkbox"
                  data-testid={`connector-endpoint-${row.endpoint}`}
                  checked={row.eligible && policy.allowed_endpoints.includes(row.endpoint)}
                  disabled={busy || !row.eligible}
                  onChange={() => toggleEndpoint(row.endpoint)}
                />
                <span>
                  <span className="n1">{row.endpoint}</span>
                  {!row.eligible && (
                    <span className="n2" data-testid={`connector-endpoint-reason-${row.endpoint}`}>
                      {row.reason ?? 'Not available'}
                    </span>
                  )}
                </span>
              </label>
              <span />
              <span />
            </li>
          ))}
        </ul>
      </section>

      {(descriptor.controls.allow_tools || descriptor.controls.vouched_only) && (
        <section className="section" aria-labelledby="connector-controls-h" data-testid="connector-controls">
          <div className="sec-h">
            <h2 id="connector-controls-h">Network options</h2>
          </div>
          {descriptor.controls.allow_tools && (
            <div className="field">
              <span id="connector-allow-tools-label">
                Allow tool calls<small>Requests that ask the model to call tools</small>
              </span>
              <button
                type="button"
                className="switch"
                role="switch"
                data-testid="connector-allow-tools"
                aria-checked={policy.allow_tools}
                aria-labelledby="connector-allow-tools-label"
                disabled={busy}
                onClick={() => void setPolicy({ allow_tools: !policy.allow_tools })}
              />
            </div>
          )}
          {descriptor.controls.vouched_only && (
            <div className="field">
              <span id="connector-vouched-only-label">
                Vouched accounts only<small>Serve only accounts someone has vouched for</small>
              </span>
              <button
                type="button"
                className="switch"
                role="switch"
                data-testid="connector-vouched-only"
                aria-checked={policy.vouched_only}
                aria-labelledby="connector-vouched-only-label"
                disabled={busy}
                onClick={() => void setPolicy({ vouched_only: !policy.vouched_only })}
              />
            </div>
          )}
        </section>
      )}
    </>
  );
}
