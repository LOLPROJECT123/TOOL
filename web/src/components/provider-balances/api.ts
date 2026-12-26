// The gateway routes this card uses. Each call throws a `GatewayProblem`; a
// status of 200 on one means the answer could not be understood.

import { GatewayProblem, getJson, postJson } from '../../mobile/shell/reach';
import { airplaneHolds } from '../airplane';
import { bounded, parseEntry, parseList, type Entry } from './logic';

const BASE = '/api/provider-balances';
/** The list waits for the providers it asks: ten seconds a request, and OpenRouter has two. */
const READ_WAIT_MS = 30000;

const unreadable = () => new GatewayProblem(200, 'The answer from TOOL could not be read.');

/** `getJson`, with a refusal the gateway gave no words for said as a sentence. */
async function ask<T>(url: string, what: string, init?: RequestInit, readMs?: number): Promise<T> {
  try {
    return await getJson<T>(url, what, init, readMs);
  } catch (e) {
    if (!(e instanceof GatewayProblem)) throw e;
    if (e.status === 200) throw unreadable();
    if (e.message !== `${what} (${e.status})`) throw e;
    const why = e.status === 404 ? `${what}. This gateway does not have it.` : `${what} (${e.status}).`;
    throw new GatewayProblem(e.status, why);
  }
}

/** Asks the providers that are switched on, so only call it for the owner. */
export async function readBalances(): Promise<Entry[]> {
  const list = parseList(await ask<unknown>(BASE, 'Could not read the balances', undefined, READ_WAIT_MS));
  if (!list) throw unreadable();
  return list;
}

/** Whether Local Only is on for the gateway, or `airplane` when Airplane Mode is what holds. Nothing is sent to a provider. */
export async function readLocalOnly(): Promise<boolean | 'airplane' | 'env'> {
  const answer = await ask<{ enabled?: unknown; airplane?: unknown; source?: unknown }>('/api/settings/local-only', 'Could not read Local Only');
  if (typeof answer.enabled !== 'boolean') throw unreadable();
  if (airplaneHolds(answer)) return 'airplane';
  // "Not locked" counts only with Airplane Mode said to be off.
  if (!answer.enabled && typeof answer.airplane !== 'boolean') throw unreadable();
  return answer.enabled && answer.source === 'env' ? 'env' : answer.enabled;
}

async function change(url: string, otherwise: string, init: RequestInit): Promise<Entry> {
  const entry = parseEntry(await ask<unknown>(url, otherwise, init));
  if (!entry) throw unreadable();
  return entry;
}

const of = (provider: string) => `${BASE}/${encodeURIComponent(provider)}`;

export const setEnabled = (provider: string, enabled: boolean): Promise<Entry> =>
  change(of(provider), 'The change was refused', postJson({ enabled }, 'PUT'));

export const askNow = (provider: string): Promise<Entry> =>
  change(`${of(provider)}/refresh`, 'The request was refused', { method: 'POST' });

/** Stores a key. Gives what the gateway says about where it is kept. */
export async function storeKey(provider: string, key: string): Promise<string> {
  const answer = await ask<{ ok?: unknown; note?: unknown; notice?: unknown }>(
    '/api/providers/key',
    'The key was refused',
    postJson({ provider, api_key: key }),
  );
  if (answer.ok !== true) throw unreadable();
  const said = [answer.note, answer.notice].filter((s): s is string => typeof s === 'string' && s !== '');
  return bounded(said.join(' ') || 'The key was stored.');
}
