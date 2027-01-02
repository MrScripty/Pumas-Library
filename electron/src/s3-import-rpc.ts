import {
  decodeS3TransferRetryState, type S3TransferRetryState,
  decodeS3PersistedImportsWire, type S3PersistedImportsWire,
  decodeS3LeftoversOutcome, type S3LeftoversOutcome,
  decodeS3DiscardOutcomeWire, type S3DiscardOutcomeWire,
  decodeS3DiscoveryOutcome, type S3DiscoveryOutcome,
  decodeS3BundleImportObservation, type S3BundleImportObservation,
  decodeS3ImportOutcome, decodeS3ImportCancelOutcome,
  type S3ImportOutcome, type S3ImportCancelOutcome, type PublicError,
} from './desktop-contract';
import { decodeS3SourcesOutcome, isS3SourceMethod, publicReason, type S3SourcesOutcome } from './s3-sources-contract';

export const S3_RPC_FAILURE = 'S3 import RPC is unavailable. Observe the same operation without resubmitting.';
export const S3_RPC_RESPONSE_LIMIT = 64 * 1024;
/** Every S3 method shares the credential-safe transport and receiving boundary. */
export function isS3ImportMethod(method: string): boolean {
  return isS3SourceMethod(method) || ['get_s3_transfer_retry', 'retry_s3_model_transfer', 'inspect_persisted_s3_imports', 'list_s3_import_leftovers', 'discard_s3_import', 'start_s3_prefix_discovery', 'start_authenticated_s3_prefix_discovery', 'get_s3_prefix_discovery', 'cancel_s3_prefix_discovery', 'start_s3_model_import', 'get_s3_model_import', 'cancel_s3_model_import',
    'start_authenticated_s3_model_import', 'start_s3_model_bundle_import',
    'start_authenticated_s3_model_bundle_import', 'get_s3_model_bundle_import'].includes(method);
}
function safeError(error: PublicError): PublicError {
  // The local producer has static errors, but a malformed/reflected transport
  // response must not carry arbitrary message text into IPC or renderer logs.
  return { code: error.code, class: error.class, message: 'The S3 import request could not be completed.' };
}
function reasonedError(error: PublicError): PublicError {
  return { ...error, message: publicReason(error.message) };
}
/**
 * Imports started from a saved source carry no secret the user typed: the
 * backend reads the keychain itself and redacts credentials from its reasons.
 * Their outcomes keep the backend's reason; every other import keeps the
 * generic message, because its request may have carried typed credentials.
 */
const REASONED_OPERATION_LIMIT = 256;
const reasonedOperations = new Set<string>();
function rememberReasoned(operationId: string): void {
  reasonedOperations.delete(operationId);
  reasonedOperations.add(operationId);
  while (reasonedOperations.size > REASONED_OPERATION_LIMIT) {
    const oldest = reasonedOperations.values().next().value;
    if (oldest === undefined) break;
    reasonedOperations.delete(oldest);
  }
}
function outcomeOperation(value: S3ImportOutcome): string | null {
  return 'operation_id' in value ? value.operation_id : null;
}
function safeOutcome(value: S3ImportOutcome, keepReason = false): S3ImportOutcome {
  const operation = outcomeOperation(value);
  const project = keepReason || (operation !== null && reasonedOperations.has(operation)) ? reasonedError : safeError;
  if (value.status === 'rejected') return { ...value, error: project(value.error) };
  if (value.status === 'finished' && value.result.status === 'failed') {
    return { ...value, result: { ...value.result, error: project(value.result.error) } };
  }
  return value;
}
export type S3RpcResult = S3ImportOutcome | S3ImportCancelOutcome | S3BundleImportObservation | S3DiscoveryOutcome | S3PersistedImportsWire | S3LeftoversOutcome | S3DiscardOutcomeWire | S3TransferRetryState | S3SourcesOutcome;
/** The privileged receiving boundary decodes before forwarding an IPC value. `secrets` are the request's credential values. */
export function decodeS3ImportRpcResult(method: string, value: unknown, secrets: readonly string[] = []): S3RpcResult {
  if (isS3SourceMethod(method) && method !== 'start_s3_source_import') {
    const decoded = decodeS3SourcesOutcome(value, secrets);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return decoded.value;
  }
  if (method === 'get_s3_transfer_retry') {
    const decoded = decodeS3TransferRetryState(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return decoded.value;
  }
  if (method === 'inspect_persisted_s3_imports') {
    const decoded = decodeS3PersistedImportsWire(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return decoded.value;
  }
  // These requests carry no credential, so a failure keeps its reason.
  if (method === 'list_s3_import_leftovers') {
    const decoded = decodeS3LeftoversOutcome(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return decoded.value.status === 'failed' ? { ...decoded.value, error: reasonedError(decoded.value.error) } : decoded.value;
  }
  if (method === 'discard_s3_import') {
    const decoded = decodeS3DiscardOutcomeWire(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return decoded.value.status === 'failed' ? { ...decoded.value, error: reasonedError(decoded.value.error) } : decoded.value;
  }
  if (method.endsWith('_s3_prefix_discovery')) {
    const decoded = decodeS3DiscoveryOutcome(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return decoded.value.status === 'rejected' ? {...decoded.value, error: safeError(decoded.value.error)} : decoded.value;
  }
  if (method === 'get_s3_model_bundle_import') {
    const decoded = decodeS3BundleImportObservation(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return { ...decoded.value, outcome: safeOutcome(decoded.value.outcome) };
  }
  if (method === 'cancel_s3_model_import') {
    const decoded = decodeS3ImportCancelOutcome(value);
    if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
    return { accepted: decoded.value.accepted, outcome: safeOutcome(decoded.value.outcome) };
  }
  const decoded = decodeS3ImportOutcome(value);
  if (decoded.status !== 'valid') throw new Error(S3_RPC_FAILURE);
  if (method === 'start_s3_source_import') {
    const operation = outcomeOperation(decoded.value);
    if (operation !== null) rememberReasoned(operation);
    return safeOutcome(decoded.value, true);
  }
  return safeOutcome(decoded.value);
}
export async function receiveS3ImportRpc(method: string, invoke: () => Promise<unknown>, secrets: readonly string[] = []): Promise<S3RpcResult> {
  try { return decodeS3ImportRpcResult(method, await invoke(), secrets); }
  catch { throw new Error(S3_RPC_FAILURE); }
}
