import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Pencil, Plus, Trash2 } from 'lucide-react';
import type { BudgetInput, BudgetStatus } from '../../../types/api-usage';
import { useBudgets } from '../../../hooks/useBudgets';
import type { Callers } from '../../../hooks/useCallers';
import { takeFocus } from '../../../utils/takeFocus';
import { ConfirmationDialog } from '../../ConfirmationDialog';
import { RowAct } from '../RowAct';
import { amountOf, budgetText, PERIOD_KINDS, scopeText, timeText, UNITS, type Limit, type Period } from './budgetText';

interface BudgetsProps {
  /** The cloud providers' names, by id. */
  providers: ReadonlyMap<string, string>;
  callers: Callers;
  /** Shows and makes only budgets of this provider, and those of all of them. */
  provider?: string;
  /** Makes only budgets of this caller, and shows those that cover it. */
  principal?: string;
  /** Reads the budgets again when it changes. */
  version?: unknown;
  /** Shown above, and only where there is something to show. */
  heading?: ReactNode;
  /** Shows nothing while there is no budget. */
  onlyWithBudgets?: boolean;
  /** Whether a budget is being entered or saved. */
  onEditing?: (editing: boolean) => void;
}

/** Whether a caller's requests count against a budget, as the backend sees it. */
function covers(budget: BudgetStatus['budget'], principal: string, callers: Callers): boolean {
  if (budget.principal) return budget.principal === principal;
  return !budget.user || budget.user === callers.userOf.get(principal);
}

/**
 * The owner's budgets for cloud models, what is left of each, and changing
 * them (ADR 0018 section 7). The backend reserves, sums and refuses.
 */
export function Budgets({ providers, callers, provider, principal, version, heading, onlyWithBudgets, onEditing }: BudgetsProps) {
  const { budgets, error, busy, save, remove } = useBudgets(version);
  /** The budget being changed; `new` for one more. */
  const [editing, setEditing] = useState<string | null>(null);
  const [removing, setRemoving] = useState<BudgetStatus | null>(null);
  const [refusal, setRefusal] = useState<string | null>(null);
  const shown = budgets?.filter(({ budget }) =>
    (provider === undefined || !budget.provider || budget.provider === provider)
    && (principal === undefined || covers(budget, principal, callers)));

  const isEditing = editing !== null || busy;
  useEffect(() => onEditing?.(isEditing), [onEditing, isEditing]);
  // A new form or a row that goes takes the focus with it. The answer can come
  // when the owner is somewhere else already.
  const list = useRef<HTMLDivElement>(null);
  const add = useRef<HTMLButtonElement>(null);
  const [refocus, setRefocus] = useState<'list' | 'add' | null>(null);
  useEffect(() => {
    if (refocus === null) return;
    const at = document.activeElement;
    // The question whether to remove one is still on its way out.
    const here = !at || at === document.body || list.current?.contains(at) || at.closest('[role="alertdialog"]');
    if (here) (refocus === 'add' ? add : list).current?.focus();
    setRefocus(null);
  }, [refocus]);

  const close = () => {
    if (editing === 'new') setRefocus('add');
    setEditing(null);
    setRefusal(null);
  };
  const form = (status?: BudgetStatus) => (
    <BudgetForm
      start={status?.budget ?? { provider, principal }}
      providers={providers}
      callers={callers}
      fixed={{ provider: provider !== undefined && !status, principal: principal !== undefined }}
      busy={busy}
      onCancel={close}
      onSave={async (budget) => {
        const refused = await save(budget);
        setRefusal(refused);
        if (!refused) close();
      }}
    />
  );
  if (onlyWithBudgets && !error && !budgets?.length) return null;

  return (
    <div ref={list} tabIndex={-1} className="budgets" data-testid="budgets">
      {heading}
      {(refusal ?? error) && <p className="message error" role="alert" data-testid="budget-refusal">{refusal ?? error}</p>}
      {shown?.length === 0 && editing !== 'new' && <p className="note">{principal === undefined ? 'No limit set.' : 'No budget.'}</p>}
      {shown && shown.length > 0 && (
        <ul className="list">
          {shown.map((status) => (
            <li key={status.budget.id} className="budget" data-testid="budget">
              <BudgetRow
                status={status}
                scope={scopeText(status.budget, providers, callers.names)}
                shared={principal !== undefined && status.budget.principal !== principal}
                busy={isEditing}
                onEdit={() => setEditing(status.budget.id)}
                onRemove={() => setRemoving(status)}
              />
              {editing === status.budget.id && form(status)}
            </li>
          ))}
        </ul>
      )}
      {editing === 'new' && form()}
      {shown && (
        <button ref={add} type="button" className="btn" disabled={isEditing} onClick={() => setEditing('new')}>
          <Plus className="i sm" aria-hidden="true" />
          Set a budget
        </button>
      )}
      <ConfirmationDialog
        isOpen={removing !== null}
        title="Remove this budget?"
        message={removing
          ? `${budgetText(removing.budget)} for ${scopeText(removing.budget, providers, callers.names)} is no longer a limit. Only you may use cloud models without a budget.`
          : ''}
        confirmLabel="Remove"
        onCancel={() => setRemoving(null)}
        onConfirm={() => {
          setRemoving(null);
          if (removing) {
            void remove(removing.budget.id).then((refused) => {
              setRefusal(refused);
              setRefocus('list');
            });
          }
        }}
      />
    </div>
  );
}

function BudgetRow({ status, scope, shared, busy, onEdit, onRemove }: {
  status: BudgetStatus;
  scope: string;
  /** Others spend from it too, so it is changed where all budgets are. */
  shared: boolean;
  busy: boolean;
  onEdit: () => void;
  onRemove: () => void;
}) {
  const { budget, spent, reserved, left, used_fraction: used, resets_at: resets, unknown_cost: unknown } = status;
  const { unit, amount } = budget.limit;
  const title = budgetText(budget);
  const name = `${title} for ${scope}`;
  const percent = Math.min(100, Math.round(used * 100));
  const facts = [
    `${amountOf(unit, spent)} used`,
    Number(reserved) > 0 && `${amountOf(unit, reserved)} held by requests that run now`,
    resets && (budget.period.kind === 'rolling_days' ? `the oldest day leaves ${timeText(resets)}` : `starts again ${timeText(resets)}`),
  ].filter(Boolean).join(' · ');
  return (
    <div className="budget-row">
      <span className="name">
        <span className="n1">{title}</span>
        <span className="n2">{scope}</span>
      </span>
      <div className="budget-use">
        <div
          className={`bar${used >= 1 ? ' over' : ''}`}
          role="meter"
          aria-label={`Used of ${name}`}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
          aria-valuetext={`${amountOf(unit, left)} left of ${amountOf(unit, amount)}`}
        >
          {percent > 0 && <span className="seg" style={{ width: `${percent}%` }} />}
        </div>
        <span className="note">{facts}</span>
        {unit === 'usd' && unknown > 0 && (
          <span className="warn-text" data-testid="budget-unknown">
            {unknown === 1 ? 'One request has' : `${unknown.toLocaleString('en-US')} requests have`} a cost that is not known and not counted here.
          </span>
        )}
      </div>
      <strong className="budget-left">{amountOf(unit, left)} left</strong>
      <div className="actions">
        {shared ? <span className="note">Shared. Change it on the Usage page</span> : (
          <>
            <RowAct label={`Change ${name}`} disabled={busy} onClick={onEdit}>
              <Pencil className="i sm" aria-hidden="true" />
            </RowAct>
            <RowAct label={`Remove ${name}`} disabled={busy} onClick={onRemove}>
              <Trash2 className="i sm" aria-hidden="true" />
            </RowAct>
          </>
        )}
      </div>
    </div>
  );
}

const USER = 'user:';

function BudgetForm({ start, providers, callers, fixed, busy, onSave, onCancel }: {
  start: Partial<BudgetInput>;
  providers: ReadonlyMap<string, string>;
  callers: Callers;
  /** What the page already says, so the form does not ask. */
  fixed: { provider: boolean; principal: boolean };
  busy: boolean;
  onSave: (budget: BudgetInput) => Promise<void>;
  onCancel: () => void;
}) {
  const [amount, setAmount] = useState(start.limit ? String(start.limit.amount) : '');
  const [unit, setUnit] = useState<Limit['unit']>(start.limit?.unit ?? 'usd');
  const [kind, setKind] = useState<Period['kind']>(start.period?.kind ?? 'month');
  const [days, setDays] = useState(start.period?.kind === 'rolling_days' ? String(start.period.days) : '30');
  const [provider, setProvider] = useState(start.provider ?? '');
  const [who, setWho] = useState(start.principal ?? (start.user ? USER + start.user : ''));
  // The one that is set stays a choice when its key or provider is gone.
  const user = who.startsWith(USER) ? who.slice(USER.length) : null;
  const known = who === '' || (user !== null && callers.users.includes(user)) || callers.budgeted.some(({ principal }) => principal === who);
  const whole = unit !== 'usd';

  const budget = (): BudgetInput => ({
    ...(start.id && { id: start.id }),
    ...(provider && { provider }),
    ...(user !== null ? { user } : who && { principal: who }),
    period: kind === 'rolling_days' ? { kind, days: Number(days) } : { kind },
    limit: unit === 'usd' ? { unit, amount: amount.trim() } : { unit, amount: Number(amount) },
  });

  return (
    <form
      className="access-form"
      aria-label={start.id ? 'Change the budget' : 'New budget'}
      onSubmit={(event) => {
        event.preventDefault();
        void onSave(budget());
      }}
    >
      <label className="budget-amount">
        <span className="lbl">At most</span>
        <input
          ref={takeFocus}
          className="input"
          required
          inputMode={whole ? 'numeric' : 'decimal'}
          pattern={whole ? '[0-9]+' : '[0-9]*[.]?[0-9]+'}
          title={whole ? 'A whole number' : 'An amount such as 5 or 12.50'}
          value={amount}
          onChange={(event) => setAmount(event.target.value)}
        />
      </label>
      <label className="budget-unit">
        <span className="lbl">Of</span>
        <select className="input" value={unit} onChange={(event) => setUnit(event.target.value as Limit['unit'])}>
          {UNITS.map((choice) => <option key={choice.unit} value={choice.unit}>{choice.label}</option>)}
        </select>
      </label>
      <label>
        <span className="lbl">Period</span>
        <select className="input" value={kind} onChange={(event) => setKind(event.target.value as Period['kind'])}>
          {PERIOD_KINDS.map((choice) => <option key={choice.kind} value={choice.kind}>{choice.label}</option>)}
        </select>
      </label>
      {kind === 'rolling_days' && (
        <label className="budget-unit">
          <span className="lbl">Days</span>
          <input className="input" type="number" required min={1} step={1} value={days} onChange={(event) => setDays(event.target.value)} />
        </label>
      )}
      {!fixed.provider && (
        <label>
          <span className="lbl">For</span>
          <select className="input" value={provider} onChange={(event) => setProvider(event.target.value)}>
            <option value="">All cloud models</option>
            {provider && !providers.has(provider) && <option value={provider}>{provider}</option>}
            {[...providers].map(([id, name]) => <option key={id} value={id}>{name}</option>)}
          </select>
        </label>
      )}
      {!fixed.principal && (
        <label>
          <span className="lbl">Used by</span>
          <select className="input" value={who} onChange={(event) => setWho(event.target.value)}>
            <option value="">Everyone together</option>
            {!known && <option value={who}>{user !== null ? `All keys of ${user}` : callers.names.get(who) ?? who}</option>}
            {callers.budgeted.map(({ principal, name }) => <option key={principal} value={principal}>{name}</option>)}
            {callers.users.map((user) => <option key={user} value={USER + user}>All keys of {user}</option>)}
          </select>
        </label>
      )}
      <button type="submit" className="btn primary" disabled={busy || !amount.trim()}>Save</button>
      <button type="button" className="btn quiet" onClick={onCancel}>Cancel</button>
    </form>
  );
}
