/**
 * Runtime decoders for the source-lookup replies. `get_source_lookup_status`
 * and `reidentify_imported_models` cross the unvalidated desktop path, so
 * each reply is proved here before the panel renders it. Extra fields are
 * tolerated (the backend adds fields additively); wrong types are refused.
 */
import type {
  BackgroundLookupState,
  BackgroundLookupStatus,
  RecordedSourceLookup,
  SourceLookupRecord,
} from '../types/api-import';

export type Decoded<T> = { ok: true; value: T } | { ok: false; message: string };

export interface SourceLookupView {
  status: BackgroundLookupStatus;
  records: RecordedSourceLookup[];
}

export interface ReidentifiedItem {
  model_id: string;
  lookup: SourceLookupRecord | null;
  applied: boolean;
  reasons: string[];
}

const RECORD_STATES = ['applied', 'lookup_not_found', 'needs_confirmation'] as const;
export const BACKGROUND_STATES: readonly BackgroundLookupState[] = [
  'queued', 'running', 'applied', 'lookup_not_found', 'needs_confirmation', 'deferred', 'failed',
];

class Invalid extends Error {}
function fail(message: string): never {
  throw new Invalid(message);
}
/**
 * The named fields of an object, copied out and still unknown. Other fields
 * are ignored, so additive backend fields do not break the panel.
 */
function object<const K extends string>(value: unknown, what: string, keys: readonly K[]): Partial<Record<K, unknown>> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail(`${what} is not an object`);
  const fields: Partial<Record<K, unknown>> = {};
  for (const key of keys) fields[key] = (value as Record<string, unknown>)[key];
  return fields;
}
function string(value: unknown, what: string): string {
  if (typeof value !== 'string') fail(`${what} is not text`);
  return value;
}
function optionalString(value: unknown, what: string): string | null {
  return value === undefined || value === null ? null : string(value, what);
}
function count(value: unknown, what: string): number {
  if (typeof value !== 'number' || !Number.isInteger(value) || value < 0) fail(`${what} is not a count`);
  return value;
}
function list(value: unknown, what: string): unknown[] {
  if (!Array.isArray(value)) fail(`${what} is not a list`);
  return value;
}
function oneOf<T extends string>(value: unknown, allowed: readonly T[], what: string): T {
  if (typeof value !== 'string' || !(allowed as readonly string[]).includes(value)) fail(`${what} is not a known state`);
  return value as T;
}

function lookupRecord(value: unknown, what: string): SourceLookupRecord {
  const raw = object(value, what, ['state', 'at', 'reason', 'candidates', 'automatic']);
  const state = oneOf(raw.state, RECORD_STATES, `${what}.state`);
  if (typeof raw.automatic !== 'boolean') fail(`${what}.automatic is not true or false`);
  const candidates = raw.candidates === undefined || raw.candidates === null
    ? undefined
    : list(raw.candidates, `${what}.candidates`).map((candidate, index) => string(candidate, `${what}.candidates[${index}]`));
  return {
    state,
    at: string(raw.at, `${what}.at`),
    reason: string(raw.reason, `${what}.reason`),
    ...(candidates ? { candidates } : {}),
    automatic: raw.automatic,
  };
}

function backgroundStatus(value: unknown): BackgroundLookupStatus {
  const raw = object(value, 'status', ['enabled', 'concurrency', 'counts', 'models', 'last_pass_at']);
  if (typeof raw.enabled !== 'boolean') fail('status.enabled is not true or false');
  const counts = object(raw.counts, 'status.counts', BACKGROUND_STATES);
  const decodedCounts = Object.fromEntries(
    BACKGROUND_STATES.map((state) => [state, count(counts[state], `status.counts.${state}`)])
  ) as Record<BackgroundLookupState, number>;
  const lastPass = optionalString(raw.last_pass_at, 'status.last_pass_at');
  return {
    enabled: raw.enabled,
    concurrency: count(raw.concurrency, 'status.concurrency'),
    counts: decodedCounts,
    models: list(raw.models, 'status.models').map((entry, index) => {
      const model = object(entry, `status.models[${index}]`, ['model_id', 'state', 'reason', 'retry_at', 'updated_at']);
      return {
        model_id: string(model.model_id, `status.models[${index}].model_id`),
        state: oneOf(model.state, BACKGROUND_STATES, `status.models[${index}].state`),
        reason: optionalString(model.reason, `status.models[${index}].reason`),
        retry_at: optionalString(model.retry_at, `status.models[${index}].retry_at`),
        updated_at: string(model.updated_at, `status.models[${index}].updated_at`),
      };
    }),
    ...(lastPass !== null ? { last_pass_at: lastPass } : {}),
  };
}

function decodeWith<T>(decode: () => T): Decoded<T> {
  try {
    return { ok: true, value: decode() };
  } catch (error) {
    if (error instanceof Invalid) return { ok: false, message: error.message };
    throw error;
  }
}

/** `get_source_lookup_status` reply. An older backend without `records` lists none. */
export function decodeSourceLookupStatus(value: unknown): Decoded<SourceLookupView> {
  return decodeWith(() => {
    const raw = object(value, 'reply', ['success', 'status', 'records']);
    if (raw.success !== true) fail('the reply does not report success');
    const records = raw.records === undefined ? [] : list(raw.records, 'records').map((entry, index) => {
      const record = object(entry, `records[${index}]`, ['model_id', 'lookup']);
      return {
        model_id: string(record.model_id, `records[${index}].model_id`),
        lookup: lookupRecord(record.lookup, `records[${index}].lookup`),
      };
    });
    return { status: backgroundStatus(raw.status), records };
  });
}

/** `reidentify_imported_models` reply, reduced to what the panel shows. */
export function decodeReidentifyReport(value: unknown): Decoded<ReidentifiedItem[]> {
  return decodeWith(() => {
    const raw = object(value, 'reply', ['success', 'report']);
    if (raw.success !== true) fail('the reply does not report success');
    const report = object(raw.report, 'report', ['items']);
    return list(report.items, 'report.items').map((entry, index) => {
      const item = object(entry, `report.items[${index}]`, ['model_id', 'lookup', 'applied', 'reasons']);
      if (typeof item.applied !== 'boolean') fail(`report.items[${index}].applied is not true or false`);
      const reasons = item.reasons === undefined
        ? []
        : list(item.reasons, `report.items[${index}].reasons`).map((reason, at) => string(reason, `report.items[${index}].reasons[${at}]`));
      return {
        model_id: string(item.model_id, `report.items[${index}].model_id`),
        lookup: item.lookup === undefined || item.lookup === null ? null : lookupRecord(item.lookup, `report.items[${index}].lookup`),
        applied: item.applied,
        reasons,
      };
    });
  });
}

/** A state name as words: `lookup_not_found` -> `lookup not found`. */
export function stateWords(state: string): string {
  return state.replaceAll('_', ' ');
}

/** A backend timestamp in the local date and time; unparseable text is shown as sent. */
export function localTime(value: string): string {
  const parsed = new Date(value);
  return Number.isNaN(parsed.getTime()) ? value : parsed.toLocaleString();
}
