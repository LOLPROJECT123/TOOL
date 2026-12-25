import { GatewayProblem, getJson, postJson } from '../../mobile/shell/reach';
import { formatMeterError, parseUsageHistoryResponse, parseUsageMeterResponse } from './format';
import type { BalancePayload, UsageHistoryResponse, UsageMeterResponse } from './types';

function toMeterProblem(error: unknown, fallback: string): GatewayProblem {
  if (error instanceof GatewayProblem) {
    return new GatewayProblem(error.status, formatMeterError(error.status, error.message || fallback));
  }
  return new GatewayProblem(0, formatMeterError(0, fallback));
}

export async function fetchUsageMeter(sessionId: string): Promise<UsageMeterResponse> {
  const url = `/api/usage-meter?session=${encodeURIComponent(sessionId)}`;
  try {
    const raw = await getJson<unknown>(url, 'Could not load usage details.');
    const parsed = parseUsageMeterResponse(raw);
    if (!parsed) {
      throw new GatewayProblem(502, 'Could not read usage details.');
    }
    return parsed;
  } catch (error) {
    throw toMeterProblem(error, 'Could not load usage details.');
  }
}

export async function fetchUsageHistory(days = 30): Promise<UsageHistoryResponse> {
  const url = `/api/usage-meter/history?days=${encodeURIComponent(String(days))}`;
  try {
    const raw = await getJson<unknown>(url, 'Could not load usage history.');
    const parsed = parseUsageHistoryResponse(raw);
    if (!parsed) {
      throw new GatewayProblem(502, 'Could not read usage history.');
    }
    return parsed;
  } catch (error) {
    throw toMeterProblem(error, 'Could not load usage history.');
  }
}

export async function saveBalance(provider: string, payload: BalancePayload): Promise<void> {
  const url = `/api/usage-meter/balance/${encodeURIComponent(provider)}`;
  let res: Response;
  try {
    res = await fetch(url, postJson(payload, 'PUT'));
  } catch {
    throw new GatewayProblem(0, formatMeterError(0));
  }
  if (!res.ok) {
    const data = await res.json().catch(() => null);
    const serverError = typeof data?.error === 'string' ? data.error : undefined;
    throw new GatewayProblem(res.status, formatMeterError(res.status, serverError || 'Could not save balance.'));
  }
}

export async function clearBalance(provider: string): Promise<void> {
  const url = `/api/usage-meter/balance/${encodeURIComponent(provider)}`;
  let res: Response;
  try {
    res = await fetch(url, { method: 'DELETE' });
  } catch {
    throw new GatewayProblem(0, formatMeterError(0));
  }
  if (!res.ok) {
    const data = await res.json().catch(() => null);
    const serverError = typeof data?.error === 'string' ? data.error : undefined;
    throw new GatewayProblem(res.status, formatMeterError(res.status, serverError || 'Could not clear balance.'));
  }
}
