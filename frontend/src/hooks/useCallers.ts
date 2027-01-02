import { useEffect, useMemo, useState } from 'react';
import { getElectronAPI } from '../api/adapter';
import type { AccessPolicyResponse, EndpointKeyRecord } from '../types/api-access';

export interface Callers {
  /** By principal, revoked keys included. One that is not here shows by its id. */
  names: ReadonlyMap<string, string>;
  /** The endpoint keys that are not revoked. */
  keys: readonly EndpointKeyRecord[];
  /** Those that may use cloud models: not revoked. */
  budgeted: readonly { principal: string; name: string }[];
  /** The user labels of the endpoint keys. */
  users: readonly string[];
  /** The user label of each endpoint key that has one, by principal. */
  userOf: ReadonlyMap<string, string>;
}

export function callersOf(policy: AccessPolicyResponse | null): Callers {
  const keys = policy?.keys ?? [];
  const principals = policy?.principals ?? [];
  return {
    names: new Map([
      ...keys.map((key) => [`endpoint_key:${key.id}`, key.label] as const),
      ...principals.map(({ principal, name }) => [principal, name] as const),
    ]),
    keys: keys.filter((key) => !key.revoked_at),
    budgeted: principals,
    users: [...new Set(keys.flatMap((key) => (key.user && !key.revoked_at ? [key.user] : [])))],
    userOf: new Map(keys.flatMap((key) => (key.user ? [[`endpoint_key:${key.id}`, key.user] as const] : []))),
  };
}

/** Names for callers, from the access policy. */
export function useCallers(): Callers {
  const [policy, setPolicy] = useState<AccessPolicyResponse | null>(null);
  useEffect(() => {
    let current = true;
    void getElectronAPI()
      ?.get_access_policy()
      .then((answer) => {
        if (current) setPolicy(answer);
      })
      .catch(() => undefined);
    return () => {
      current = false;
    };
  }, []);
  return useMemo(() => callersOf(policy), [policy]);
}
