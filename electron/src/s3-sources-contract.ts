/**
 * Saved S3 sources across the desktop boundary.
 *
 * Rust (`pumas-rpc` `contract/s3_sources.rs`, core `api/s3_sources.rs`) owns
 * validation, storage and the OS keychain. These closed decoders prove only
 * the shapes the desktop sends and receives: a source never carries a secret
 * back (only `has_stored_secret`), and a secret travels only in the
 * `credentials` of a create or update request.
 */
import { decodeS3CredentialParams, type DecodeOutcome, type PublicError, type S3CredentialParams } from './desktop-contract';

export const S3_SOURCE_METHODS = [
  'list_s3_sources',
  'create_s3_source',
  'update_s3_source',
  'delete_s3_source',
  'start_s3_source_import',
] as const;
export type S3SourceMethod = (typeof S3_SOURCE_METHODS)[number];

export function isS3SourceMethod(method: string): method is S3SourceMethod {
  return (S3_SOURCE_METHODS as readonly string[]).includes(method);
}

export type S3SourceAddressing = 'path' | 'virtual_hosted';
export type S3SourceCredentialMode =
  | { mode: 'anonymous' }
  | { mode: 'default_chain' }
  | { mode: 'keychain' }
  | { mode: 'profile'; profile: string };

export interface S3SourceConfig {
  name: string;
  uri: string;
  endpoint?: string | null;
  region?: string | null;
  addressing?: S3SourceAddressing | null;
  allow_loopback_http?: boolean;
  credentials: S3SourceCredentialMode;
}

export interface S3SavedSource {
  id: string;
  name: string;
  uri: string;
  endpoint: string | null;
  region: string | null;
  addressing: S3SourceAddressing | null;
  allow_loopback_http: boolean;
  credentials: S3SourceCredentialMode;
  has_stored_secret: boolean;
}

export type S3KeychainStatus = { status: 'available' } | { status: 'unavailable'; reason: string };

export type S3SourcesOutcome =
  | { status: 'listed'; sources: S3SavedSource[]; keychain: S3KeychainStatus }
  | { status: 'saved'; source: S3SavedSource }
  | { status: 'deleted'; deleted: boolean }
  | { status: 'rejected'; error: PublicError }
  | { status: 'unavailable' };

export interface S3SourceSaveParams { config: S3SourceConfig; credentials?: S3CredentialParams | null }
export interface S3SourceUpdateParams extends S3SourceSaveParams { id: string }
export interface S3SourceImportParams {
  operation_id: string;
  source_id: string;
  primary?: string | null;
  family: string;
  official_name: string;
  model_type?: string | null;
  pipeline_tag?: string | null;
}

/** The reason text crossing to the renderer: bounded and single-line. */
export const S3_SOURCE_REASON_LIMIT = 1024;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const ERROR_CLASSES = ['invalid_request', 'not_found', 'conflict', 'cancelled', 'unavailable', 'operation_failed', 'internal'];

class Invalid extends Error {}
function fail(what: string): never {
  throw new Invalid(what);
}
function record(value: unknown, what: string): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)) fail(`${what} must be an object`);
  return value as Record<string, unknown>;
}
function closed(value: Record<string, unknown>, allowed: readonly string[], what: string): void {
  for (const key of Object.keys(value)) if (!allowed.includes(key)) fail(`${what} has an unknown field`);
}
function text(value: unknown, what: string, max: number): string {
  if (typeof value !== 'string' || value.length === 0 || value.length > max) fail(`${what} must be text of 1 to ${max} characters`);
  return value;
}
function optionalText(value: unknown, what: string, max: number): string | null {
  return value === undefined || value === null ? null : text(value, what, max);
}
function id(value: unknown, what: string): string {
  if (typeof value !== 'string' || !UUID.test(value)) fail(`${what} must be a lowercase UUID`);
  return value;
}
function addressing(value: unknown): S3SourceAddressing | null {
  if (value === undefined || value === null) return null;
  if (value !== 'path' && value !== 'virtual_hosted') fail('addressing must be path or virtual_hosted');
  return value;
}
function credentialMode(value: unknown): S3SourceCredentialMode {
  const mode = record(value, 'credentials');
  if (mode.mode === 'profile') {
    closed(mode, ['mode', 'profile'], 'credentials');
    return { mode: 'profile', profile: text(mode.profile, 'profile', 255) };
  }
  closed(mode, ['mode'], 'credentials');
  if (mode.mode === 'anonymous' || mode.mode === 'default_chain' || mode.mode === 'keychain') return { mode: mode.mode };
  return fail('credentials.mode must be anonymous, default_chain, profile or keychain');
}
function boolean(value: unknown, what: string): boolean {
  if (typeof value !== 'boolean') fail(`${what} must be true or false`);
  return value;
}

function config(value: unknown): S3SourceConfig {
  const raw = record(value, 'config');
  closed(raw, ['name', 'uri', 'endpoint', 'region', 'addressing', 'allow_loopback_http', 'credentials'], 'config');
  return {
    name: text(raw.name, 'name', 255),
    uri: text(raw.uri, 'uri', 2048),
    endpoint: optionalText(raw.endpoint, 'endpoint', 2048),
    region: optionalText(raw.region, 'region', 64),
    addressing: addressing(raw.addressing),
    allow_loopback_http: raw.allow_loopback_http === undefined ? false : boolean(raw.allow_loopback_http, 'allow_loopback_http'),
    credentials: credentialMode(raw.credentials),
  };
}

function secret(value: unknown): S3CredentialParams | null {
  if (value === undefined || value === null) return null;
  const decoded = decodeS3CredentialParams(value);
  if (decoded.status !== 'valid') fail('credentials must be an access key, secret key and optional session token');
  return decoded.value;
}

function decodeWith<T>(decode: () => T): DecodeOutcome<T> {
  try {
    return { status: 'valid', value: decode() };
  } catch (error) {
    if (error instanceof Invalid) return { status: 'invalid', message: error.message };
    throw error;
  }
}

/** Request parameters, copied into fresh frozen objects. */
export function decodeS3SourceParams(method: S3SourceMethod, value: unknown): DecodeOutcome<Record<string, unknown>> {
  return decodeWith(() => {
    const raw = record(value ?? {}, 'params');
    switch (method) {
      case 'list_s3_sources':
        closed(raw, [], 'params');
        return Object.freeze({});
      case 'delete_s3_source':
        closed(raw, ['id'], 'params');
        return Object.freeze({ id: id(raw.id, 'id') });
      case 'create_s3_source':
      case 'update_s3_source': {
        closed(raw, method === 'create_s3_source' ? ['config', 'credentials'] : ['id', 'config', 'credentials'], 'params');
        const credentials = secret(raw.credentials);
        return Object.freeze({
          ...(method === 'update_s3_source' ? { id: id(raw.id, 'id') } : {}),
          config: Object.freeze(config(raw.config)),
          ...(credentials ? { credentials: Object.freeze({ ...credentials }) } : {}),
        });
      }
      case 'start_s3_source_import': {
        closed(raw, ['operation_id', 'source_id', 'primary', 'family', 'official_name', 'model_type', 'pipeline_tag'], 'params');
        const params: S3SourceImportParams = {
          operation_id: id(raw.operation_id, 'operation_id'),
          source_id: id(raw.source_id, 'source_id'),
          family: text(raw.family, 'family', 255),
          official_name: text(raw.official_name, 'official_name', 255),
        };
        const primary = optionalText(raw.primary, 'primary', 1024);
        const modelType = optionalText(raw.model_type, 'model_type', 255);
        const pipelineTag = optionalText(raw.pipeline_tag, 'pipeline_tag', 255);
        if (primary !== null) params.primary = primary;
        if (modelType !== null) params.model_type = modelType;
        if (pipelineTag !== null) params.pipeline_tag = pipelineTag;
        return Object.freeze(params);
      }
    }
  });
}

/** A backend reason as it may cross to the renderer, without any secret the request carried. */
export function publicReason(message: unknown, secrets: readonly string[] = []): string {
  if (typeof message !== 'string') return 'The S3 source request could not be completed.';
  // eslint-disable-next-line no-control-regex
  let reason = message.replace(/[\u0000-\u001f\u007f]/g, ' ').trim();
  for (const value of secrets) if (value) reason = reason.split(value).join('[redacted]');
  return reason.slice(0, S3_SOURCE_REASON_LIMIT) || 'The S3 source request could not be completed.';
}

function publicError(value: unknown, secrets: readonly string[]): PublicError {
  const raw = record(value, 'error');
  closed(raw, ['code', 'class', 'message'], 'error');
  if (typeof raw.code !== 'number' || !Number.isInteger(raw.code)) fail('error.code must be an integer');
  if (typeof raw.class !== 'string' || !ERROR_CLASSES.includes(raw.class)) fail('error.class is not a public error class');
  return { code: raw.code, class: raw.class as PublicError['class'], message: publicReason(raw.message, secrets) };
}

function savedSource(value: unknown): S3SavedSource {
  const raw = record(value, 'source');
  closed(raw, ['id', 'name', 'uri', 'endpoint', 'region', 'addressing', 'allow_loopback_http', 'credentials', 'has_stored_secret'], 'source');
  const decoded = config({
    name: raw.name, uri: raw.uri, endpoint: raw.endpoint, region: raw.region,
    addressing: raw.addressing, allow_loopback_http: raw.allow_loopback_http, credentials: raw.credentials,
  });
  return {
    id: id(raw.id, 'source.id'),
    name: decoded.name,
    uri: decoded.uri,
    endpoint: decoded.endpoint ?? null,
    region: decoded.region ?? null,
    addressing: decoded.addressing ?? null,
    allow_loopback_http: decoded.allow_loopback_http ?? false,
    credentials: decoded.credentials,
    has_stored_secret: boolean(raw.has_stored_secret, 'has_stored_secret'),
  };
}

function keychain(value: unknown): S3KeychainStatus {
  const raw = record(value, 'keychain');
  if (raw.status === 'available') {
    closed(raw, ['status'], 'keychain');
    return { status: 'available' };
  }
  closed(raw, ['status', 'reason'], 'keychain');
  if (raw.status !== 'unavailable') fail('keychain.status must be available or unavailable');
  return { status: 'unavailable', reason: publicReason(raw.reason) };
}

/** A saved-source result; `secrets` are the request's credential values, never echoed back. */
export function decodeS3SourcesOutcome(value: unknown, secrets: readonly string[] = []): DecodeOutcome<S3SourcesOutcome> {
  return decodeWith((): S3SourcesOutcome => {
    const raw = record(value, 'result');
    switch (raw.status) {
      case 'listed':
        closed(raw, ['status', 'sources', 'keychain'], 'result');
        if (!Array.isArray(raw.sources)) fail('sources must be a list');
        return { status: 'listed', sources: raw.sources.map(savedSource), keychain: keychain(raw.keychain) };
      case 'saved':
        closed(raw, ['status', 'source'], 'result');
        return { status: 'saved', source: savedSource(raw.source) };
      case 'deleted':
        closed(raw, ['status', 'deleted'], 'result');
        return { status: 'deleted', deleted: boolean(raw.deleted, 'deleted') };
      case 'rejected':
        closed(raw, ['status', 'error'], 'result');
        return { status: 'rejected', error: publicError(raw.error, secrets) };
      case 'unavailable':
        closed(raw, ['status'], 'result');
        return { status: 'unavailable' };
      default:
        return fail('result.status is not a saved-source outcome');
    }
  });
}

/** Credential values a request carries, so a reply can never echo them. */
export function requestSecrets(params: Record<string, unknown>): string[] {
  const credentials = params.credentials as Partial<S3CredentialParams> | undefined;
  if (!credentials) return [];
  return [credentials.access_key_id, credentials.secret_access_key, credentials.session_token]
    .filter((value): value is string => typeof value === 'string' && value.length > 0);
}
