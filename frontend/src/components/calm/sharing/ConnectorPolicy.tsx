import { useState } from 'react';
import type { ConnectorDescriptor, ConnectorPolicy as Policy } from '@pumas/desktop-contract';
import type { ModelInfo } from '../../../types/apps';
import type { ConnectorCommand } from '../../../hooks/useConnectors';
import { KindIcon } from '../kinds';
import { endpointText } from './connectorText';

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
      style={{ width: 160 }}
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

/** One switch row in the options section; its reason, when the backend gives one, sits under the label. */
function SwitchField({ id, label, hint, checked, disabled, onToggle }: {
  id: string;
  label: string;
  hint?: string | null | undefined;
  checked: boolean;
  disabled: boolean;
  onToggle: () => void;
}) {
  return (
    <div className="field">
      <span id={`${id}-label`}>
        {label}
        {hint && <small data-testid={`${id}-reason`}>{hint}</small>}
      </span>
      <button
        type="button"
        className="switch"
        role="switch"
        data-testid={id}
        aria-checked={checked}
        aria-labelledby={`${id}-label`}
        disabled={disabled}
        onClick={onToggle}
      />
    </div>
  );
}

/** Model picks, then the network options. Eligibility and every reason are the backend's. */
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
      .map((pick) => ({ model_id: pick.model_id, eligible: false, reason: undefined as string | null | undefined })),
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
  const max = descriptor.controls.concurrency?.max;

  return (
    <>
      <section className="section" aria-labelledby="connector-models-h" data-testid="connector-models">
        <div className="sec-h">
          <h2 id="connector-models-h">Shared models</h2>
          <p>Offered only while served</p>
        </div>
        {rows.length === 0 ? (
          <p className="note">No library model can be shared.</p>
        ) : (
          <ul className="list">
            {rows.map(({ model_id: modelId, eligible, reason }) => {
              const model = names.get(modelId);
              const pick = picked.get(modelId);
              return (
                <li key={modelId} className="li" data-testid={`connector-model-row-${modelId}`}>
                  {model ? <KindIcon category={model.category} /> : <span />}
                  <label className="name pick">
                    <input
                      type="checkbox"
                      data-testid={`connector-model-${modelId}`}
                      checked={Boolean(pick)}
                      disabled={busy || (!eligible && !pick)}
                      onChange={() => togglePick(modelId)}
                    />
                    <span>
                      <span className="n1">{model?.name ?? modelId}</span>
                      {!eligible && reason && (
                        <span className="n2" data-testid={`connector-model-reason-${modelId}`}>{reason}</span>
                      )}
                    </span>
                  </label>
                  {pick ? (
                    <span className={`served${pick.served ? ' on' : ''}`} data-testid={`connector-model-served-${modelId}`}>
                      <i aria-hidden="true" />
                      {pick.served ? 'Served' : 'Not served'}
                    </span>
                  ) : <span />}
                  {pick ? <AliasInput key={pick.alias} modelId={modelId} alias={pick.alias} onSave={(alias) => saveAlias(modelId, alias)} /> : <span />}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      <section className="section" aria-labelledby="connector-options-h" data-testid="connector-controls">
        <div className="sec-h">
          <h2 id="connector-options-h">Network options</h2>
        </div>
        {max !== undefined && (
          <div className="field" data-testid="connector-slots">
            <span>
              Calls at once
              <small>Set at start by the shared models’ presets</small>
            </span>
            <span className="field-value">
              {policy.slots ?? '–'} <span className="note">of {max}</span>
            </span>
          </div>
        )}
        <div role="group" aria-labelledby="connector-endpoints-h" data-testid="connector-endpoints">
          <h3 className="group-h" id="connector-endpoints-h">Requests</h3>
          {policy.endpoints.map((row) => (
            <SwitchField
              key={row.endpoint}
              id={`connector-endpoint-${row.endpoint}`}
              label={endpointText(row.endpoint)}
              hint={row.eligible ? null : row.reason ?? 'Not available'}
              checked={row.eligible && policy.allowed_endpoints.includes(row.endpoint)}
              disabled={busy || !row.eligible}
              onToggle={() => toggleEndpoint(row.endpoint)}
            />
          ))}
        </div>
        {descriptor.controls.allow_tools && (
          <SwitchField
            id="connector-allow-tools"
            label="Tool calls"
            checked={policy.allow_tools}
            disabled={busy}
            onToggle={() => void setPolicy({ allow_tools: !policy.allow_tools })}
          />
        )}
        {descriptor.controls.vouched_only && (
          <SwitchField
            id="connector-vouched-only"
            label="Vouched accounts only"
            checked={policy.vouched_only}
            disabled={busy}
            onToggle={() => void setPolicy({ vouched_only: !policy.vouched_only })}
          />
        )}
      </section>
    </>
  );
}
