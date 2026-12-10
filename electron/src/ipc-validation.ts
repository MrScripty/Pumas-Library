import type { OpenDialogOptions } from 'electron';
import {
  isRpcMethodName,
  rpcMethodContract,
  RPC_METHOD_NAMES,
  withoutUndefinedFields,
  type RpcMethodName,
} from './rpc-method-registry';

export const ALLOWED_RPC_METHODS = RPC_METHOD_NAMES;

export type ApiCallPayload = {
  method: RpcMethodName;
  params: Record<string, unknown>;
};

type DialogProperty = NonNullable<OpenDialogOptions['properties']>[number];

const ALLOWED_DIALOG_PROPERTIES = new Set<DialogProperty>([
  'openFile',
  'openDirectory',
  'multiSelections',
  'showHiddenFiles',
  'createDirectory',
  'promptToCreate',
  'noResolveAliases',
  'treatPackageAsDirectory',
  'dontAddToRecent',
]);

/**
 * Admit one renderer `api:call`: the method must be in the RPC contract, and
 * its parameters must decode with that method's request decoder. Main decodes
 * even when preload already did, because a renderer can bypass preload. The
 * returned parameters are the decoder's copied value, never the renderer's
 * object. A rejection names the failed rule and location, never a value.
 */
export function validateApiCallPayload(rawMethod: unknown, rawParams: unknown): ApiCallPayload {
  if (typeof rawMethod !== 'string' || rawMethod.length === 0) {
    throw new Error('Invalid API method payload');
  }
  if (!isRpcMethodName(rawMethod)) {
    throw new Error(`Unknown API method: ${rawMethod.slice(0, 64)}`);
  }
  // An omitted parameter object is the empty request; JSON omits undefined.
  const params = rawParams === undefined ? {} : withoutUndefinedFields(rawParams);
  const decoded = rpcMethodContract(rawMethod).request(params);
  if (decoded.status !== 'valid') {
    throw new Error(`Invalid API params for method: ${rawMethod}: ${decoded.message}`);
  }
  return { method: rawMethod, params: decoded.value as Record<string, unknown> };
}

export function sanitizeOpenDialogOptions(rawOptions: unknown): OpenDialogOptions {
  if (!isPlainRecord(rawOptions)) {
    throw new Error('Invalid dialog options payload');
  }

  const options: OpenDialogOptions = {};

  if (typeof rawOptions.title === 'string') {
    options.title = rawOptions.title;
  }

  if (typeof rawOptions.defaultPath === 'string') {
    options.defaultPath = rawOptions.defaultPath;
  }

  if (typeof rawOptions.buttonLabel === 'string') {
    options.buttonLabel = rawOptions.buttonLabel;
  }

  if (typeof rawOptions.message === 'string') {
    options.message = rawOptions.message;
  }

  if (Array.isArray(rawOptions.properties)) {
    const properties = rawOptions.properties.filter(isDialogProperty);
    if (properties.length > 0) {
      options.properties = properties;
    }
  }

  if (Array.isArray(rawOptions.filters)) {
    const filters = rawOptions.filters
      .map((filter) => sanitizeDialogFilter(filter))
      .filter((filter): filter is NonNullable<OpenDialogOptions['filters']>[number] =>
        filter !== null
      );
    if (filters.length > 0) {
      options.filters = filters;
    }
  }

  return options;
}

export function validateExternalUrl(rawUrl: unknown): string {
  if (typeof rawUrl !== 'string') {
    throw new Error('Invalid URL payload');
  }

  let parsedUrl: URL;
  try {
    parsedUrl = new URL(rawUrl);
  } catch {
    throw new Error('Invalid URL');
  }

  if (parsedUrl.protocol !== 'http:' && parsedUrl.protocol !== 'https:') {
    throw new Error('Only http/https URLs are allowed');
  }

  return parsedUrl.toString();
}

function sanitizeDialogFilter(
  rawFilter: unknown
): NonNullable<OpenDialogOptions['filters']>[number] | null {
  if (!isPlainRecord(rawFilter)) {
    return null;
  }

  if (typeof rawFilter.name !== 'string' || !Array.isArray(rawFilter.extensions)) {
    return null;
  }

  const extensions = rawFilter.extensions.filter(
    (extension): extension is string => typeof extension === 'string' && extension.length > 0
  );

  if (extensions.length === 0) {
    return null;
  }

  return {
    name: rawFilter.name,
    extensions,
  };
}

function isDialogProperty(value: unknown): value is DialogProperty {
  return typeof value === 'string' && ALLOWED_DIALOG_PROPERTIES.has(value as DialogProperty);
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
