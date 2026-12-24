/** Metric certainty classification returned by /api/usage-meter. */
export type Kind = 'exact' | 'estimated' | 'unknown';

export interface MeterValue {
  kind: Kind;
  value?: number;
  source?: string;
  measured_at?: string;
  unit: string;
  at_least?: boolean;
}

export interface MoneyProviderLine {
  provider: string;
  no_cost: boolean;
  spent?: MeterValue;
  reserved?: MeterValue;
  unconfirmed?: MeterValue;
  unconfirmed_calls?: number | null;
}

export interface MoneyPeriod {
  no_cost: boolean;
  spent: MeterValue;
  reserved?: MeterValue;
  unconfirmed?: MeterValue;
  unconfirmed_calls?: number | null;
  note?: string;
  providers: MoneyProviderLine[];
}

export interface UsageMeterContext {
  provider: string;
  model: string;
  model_is_last_request: boolean;
  used: MeterValue;
  total: MeterValue;
  percent: MeterValue;
}

export interface BalanceEntry {
  provider: string;
  reported: MeterValue;
  entered: { amount: MeterValue; date: string } | null;
  remaining: MeterValue;
  used_more_than_entered?: boolean;
  note?: string;
}

export interface PlanEntry {
  provider: string;
  used: MeterValue;
  resets_at: MeterValue;
}

export interface UsageMeterResponse {
  session_id: string;
  generated_at: string;
  context: UsageMeterContext;
  speed: { last_reply: MeterValue };
  money: {
    currency: string;
    chat: MoneyPeriod;
    today: MoneyPeriod & { date?: string };
    all_time: MoneyPeriod & { since?: string | null };
  };
  balances: BalanceEntry[];
  plans: PlanEntry[];
}

export interface UsageHistoryRow {
  date: string;
  provider: string;
  no_cost: boolean;
  spent?: MeterValue;
  reserved?: MeterValue;
  unconfirmed?: MeterValue;
  unconfirmed_calls?: number | null;
}

export interface UsageHistoryResponse {
  from: string;
  to: string;
  currency: string;
  rows: UsageHistoryRow[];
}

export interface BalancePayload {
  amount: number;
  currency: string;
  date: string;
}
