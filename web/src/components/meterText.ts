import { formatMoney } from './usage-meter/format.ts';

// What the full layout prints beside the meter. The money words are the
// meter's own, and the groups are those the gateway counts by.

const NOT_KNOWN = new Set([
  'reserved_upper_bound_usage_not_reported',
  'declined_usage_not_reported_may_not_be_billed',
  'price_row_other_model_unconfirmed',
]);
const ESTIMATES = new Set(['estimated', 'reported_tokens_official_rate', 'price_row', 'price_row_answering_model']);

export interface CostRecord {
  est_cost_usd?: number;
  cost_source?: string;
  residency?: string;
}

/** The cost of one reply, never a figure without saying where it is from. */
export function replyCost(record: CostRecord): string {
  const { est_cost_usd: cost, cost_source: source = '', residency } = record;
  const known = typeof cost === 'number' && Number.isFinite(cost) && cost >= 0;
  if (source === 'free_destination' || (known && cost === 0 && residency !== undefined && residency !== 'Third-party API')) {
    return 'No cost';
  }
  if (!known || NOT_KNOWN.has(source)) return 'Cost: Unknown';
  const money = formatMoney({ kind: 'estimated', value: cost, unit: 'USD' });
  if (source === 'openrouter_billed') return `${money} billed by the provider`;
  if (source === 'declined_may_not_be_billed') return `est. ${money}, may not be billed`;
  return ESTIMATES.has(source) ? `est. ${money}` : `${money} (source unknown)`;
}

export interface GpuFigures {
  vram_total_gb?: number;
  vram_free_gb?: number;
  est_bandwidth_gbps?: number;
}

// The gateway writes 0 for a size it could not read.
const above = (value: unknown): value is number => typeof value === 'number' && Number.isFinite(value) && value > 0;

/** "free / total". Windows' own device list gives no free memory: that one is a guess. */
export function gpuMemory(gpu: GpuFigures, source: string): string {
  const { vram_total_gb: total, vram_free_gb: free } = gpu;
  if (!above(total)) return 'Unknown';
  // With the size known, nothing free is a real reading.
  const freeKnown = above(free) || free === 0;
  const guess = source.includes('windows-cim') ? 'est. ' : '';
  return `${freeKnown ? `${guess}${free}` : 'Unknown'} / ${total} GB`;
}

export function gpuBandwidth(gpu: GpuFigures): string {
  return above(gpu.est_bandwidth_gbps) ? `${gpu.est_bandwidth_gbps} GB/s` : 'Unknown';
}

/**
 * A chat with messages but no reply that carries figures, as a copy made by
 * `/branch`: the meter has nothing to count the context from.
 */
export function contextNotKnown(events: ReadonlyArray<{ event_type: string; payload?: { metrics?: unknown } }>): boolean {
  return events.some((e) => e.event_type === 'message') && !events.some((e) => e.payload?.metrics);
}
