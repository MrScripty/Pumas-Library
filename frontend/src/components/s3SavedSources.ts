/**
 * Pure projections for the saved S3 sources panel. The backend validates and
 * stores sources; these helpers only turn form drafts into the request shapes
 * and render backend values as words.
 */
import type {
  S3SavedSource,
  S3SourceAddressing,
  S3SourceConfig,
  S3SourceCredentialMode,
  S3SourceImportParams,
  S3SourceSecret,
} from '../types/api-s3-sources';

export type CredentialModeName = S3SourceCredentialMode['mode'];

/** A source being created or edited. Secret fields live only in the form. */
export interface SourceDraft {
  name: string;
  uri: string;
  endpoint: string;
  region: string;
  addressing: '' | S3SourceAddressing;
  allowLoopbackHttp: boolean;
  mode: CredentialModeName;
  profile: string;
}

export interface SecretDraft {
  accessKeyId: string;
  secretAccessKey: string;
  sessionToken: string;
}

export const EMPTY_SECRET: SecretDraft = { accessKeyId: '', secretAccessKey: '', sessionToken: '' };

export function emptyDraft(): SourceDraft {
  return { name: '', uri: '', endpoint: '', region: '', addressing: '', allowLoopbackHttp: false, mode: 'anonymous', profile: '' };
}

export function draftFromSource(source: S3SavedSource): SourceDraft {
  return {
    name: source.name,
    uri: source.uri,
    endpoint: source.endpoint ?? '',
    region: source.region ?? '',
    addressing: source.addressing ?? '',
    allowLoopbackHttp: source.allow_loopback_http,
    mode: source.credentials.mode,
    profile: source.credentials.mode === 'profile' ? source.credentials.profile : '',
  };
}

function optional(value: string): string | null {
  const trimmed = value.trim();
  return trimmed ? trimmed : null;
}

export function configFromDraft(draft: SourceDraft): S3SourceConfig {
  const credentials: S3SourceCredentialMode =
    draft.mode === 'profile' ? { mode: 'profile', profile: draft.profile.trim() } : { mode: draft.mode };
  return {
    name: draft.name.trim(),
    uri: draft.uri.trim(),
    endpoint: optional(draft.endpoint),
    region: optional(draft.region),
    addressing: draft.addressing || null,
    allow_loopback_http: draft.allowLoopbackHttp,
    credentials,
  };
}

/**
 * Keys to send: only for a keychain source, and only when typed. An edit with
 * empty key fields sends none, which keeps the stored secret.
 */
export function secretFromDraft(mode: CredentialModeName, secret: SecretDraft): S3SourceSecret | null {
  if (mode !== 'keychain') return null;
  if (!secret.accessKeyId && !secret.secretAccessKey && !secret.sessionToken) return null;
  return {
    access_key_id: secret.accessKeyId,
    secret_access_key: secret.secretAccessKey,
    ...(secret.sessionToken ? { session_token: secret.sessionToken } : {}),
  };
}

export function credentialModeLabel(credentials: S3SourceCredentialMode): string {
  switch (credentials.mode) {
    case 'anonymous':
      return 'Anonymous (public bucket)';
    case 'default_chain':
      return 'AWS credential chain';
    case 'profile':
      return `AWS profile ${credentials.profile}`;
    case 'keychain':
      return 'Keys in the OS keychain';
  }
}

export interface ImportDraft {
  family: string;
  officialName: string;
  primary: string;
  modelType: string;
  pipelineTag: string;
}

export const EMPTY_IMPORT: ImportDraft = { family: '', officialName: '', primary: '', modelType: '', pipelineTag: '' };

/** The import request; empty optional fields are omitted, not sent empty. */
export function importRequest(operationId: string, sourceId: string, draft: ImportDraft): S3SourceImportParams {
  const request: S3SourceImportParams = {
    operation_id: operationId,
    source_id: sourceId,
    family: draft.family.trim(),
    official_name: draft.officialName.trim(),
  };
  const primary = optional(draft.primary);
  const modelType = optional(draft.modelType);
  const pipelineTag = optional(draft.pipelineTag);
  if (primary) request.primary = primary;
  if (modelType) request.model_type = modelType;
  if (pipelineTag) request.pipeline_tag = pipelineTag;
  return request;
}

/** A decimal u64 byte count for display only. */
export function displayBytes(decimal: string): number {
  const value = Number(decimal);
  return Number.isFinite(value) ? value : 0;
}
