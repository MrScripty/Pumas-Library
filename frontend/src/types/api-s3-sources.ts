/**
 * Saved S3 sources as the desktop receives them. Electron main and preload
 * decode these closed shapes (`electron/src/s3-sources-contract.ts`) from the
 * backend's `list_s3_sources`/`create_s3_source`/`update_s3_source`/
 * `delete_s3_source` replies. A source never carries a secret back; only
 * `has_stored_secret` says whether the OS keychain holds one.
 */
import type { PublicError } from '@pumas/desktop-contract';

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

/** Keys typed for a `keychain` source; sent only on create or update. */
export interface S3SourceSecret {
  access_key_id: string;
  secret_access_key: string;
  session_token?: string | null;
}

export interface S3SourceImportParams {
  operation_id: string;
  source_id: string;
  primary?: string | null;
  family: string;
  official_name: string;
  model_type?: string | null;
  pipeline_tag?: string | null;
}
