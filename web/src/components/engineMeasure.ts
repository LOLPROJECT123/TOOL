// "Measure this model" (#118): the shapes the gateway answers with, and the
// words the page puts them in. Every figure the engine did not report reads
// "unknown", never 0.

import { SAMPLING } from './engineSettings';

export interface Row {
  key: string;
  label: string;
  unit: 'tok_per_sec' | 'ms' | 'tokens';
  median: number | null;
  min: number | null;
  max: number | null;
  runs: number;
  /** What a reader has to know about the figure. */
  note?: string | null;
}

export interface Figures {
  rows: Row[];
  long_tokens: number | null;
  long_tokens_estimated: boolean;
  shortened: boolean;
  long_skipped: string | null;
  disturbed: boolean;
  could_tell: boolean;
}

export interface Side {
  side: 'A' | 'B';
  settings: Record<string, number | string | null>;
  figures: Figures | null;
  current: boolean | null;
  other: string | null;
}

export interface Result {
  id: string;
  created_at: string;
  state: string;
  note: string | null;
  model_id: string;
  model_name: string;
  model_sha256: string;
  changed: string[];
  sides: Side[];
  verdicts: { key: string; text: string }[];
}

export interface View {
  running: { id: string; step: string; cancelling: boolean } | null;
  server: { model_name: string; sha256: string } | null;
  results: Result[];
}

export const NOT_CONFIRMED_START =
  'Could not confirm whether the measurement started. The state below shows it once TOOL answers.';
export const NOT_CONFIRMED_CANCEL = 'Could not confirm the cancel. The state below shows it once TOOL answers.';
export const NOT_CONFIRMED_SAVE = 'Could not confirm whether the settings were saved.';
export const NOT_CONFIRMED_REMOVE = 'Could not confirm the removal.';

const NUMBERS = [
  ['context', 'Context in all', 256, 1048576],
  ['parallel', 'Parallel slots', 1, 16],
  ['gpu_layers', 'GPU layers', 0, 999],
  ['cache_ram_mib', 'Prompt cache in RAM (MiB)', 0, 32768],
] as const;

const CHOICES = [
  ['flash_attention', 'Flash attention', ['auto', 'on', 'off']],
  ['kv_type_k', 'KV cache type K', ['f16', 'q8_0', 'q4_0']],
  ['kv_type_v', 'KV cache type V', ['f16', 'q8_0', 'q4_0']],
] as const;

export interface Setting {
  key: string;
  label: string;
  values: readonly string[] | null;
  min?: number;
  max?: number;
}

/** The settings of which a comparison changes exactly one. */
export const SETTINGS: Setting[] = [
  ...NUMBERS.map(([key, label, min, max]) => ({ key, label, values: null, min, max })),
  ...CHOICES.map(([key, label, values]) => ({ key, label, values })),
];

/** The one changed setting to send, or null while nothing usable is entered. */
export function change(key: string, value: string): Record<string, number | string> | null {
  const setting = SETTINGS.find((s) => s.key === key);
  const text = value.trim();
  if (!setting || text === '') return null;
  if (setting.values) return setting.values.includes(text) ? { [key]: text } : null;
  const n = Number(text);
  return Number.isInteger(n) && n >= setting.min! && n <= setting.max! ? { [key]: n } : null;
}

const UNITS = { tok_per_sec: ' tokens/s', ms: ' ms', tokens: ' tokens' };

/** Median and range of a row. */
export function rowText(row: Row): string {
  if (row.median == null || row.min == null || row.max == null) return row.note ? `unknown: ${row.note}` : 'unknown';
  const unit = UNITS[row.unit];
  const runs = row.runs === 1 ? '1 run' : `${row.runs} runs`;
  return `${row.median}${unit} (${row.min} to ${row.max}, ${runs})`;
}

export function longPromptText(f: Figures): string {
  if (f.long_skipped) return f.long_skipped;
  const size =
    f.long_tokens == null
      ? 'unknown size'
      : f.long_tokens_estimated
        ? `about ${f.long_tokens} tokens (TOOL's estimate)`
        : `${f.long_tokens} tokens (as the engine counted)`;
  return `Long prompt: ${size}${f.shortened ? ', shortened to fit the context' : ''}.`;
}

export function disturbedText(f: Figures): string {
  if (f.disturbed) return 'Something else used the model while measuring.';
  return f.could_tell ? '' : 'TOOL could not tell whether something else used the model while measuring.';
}

const STATES: Record<string, string> = {
  running: 'Measuring',
  done: 'Done',
  failed: 'Failed',
  cancelled: 'Cancelled',
  ended_early: 'Ended early',
  not_restored: 'Old settings not restored',
};

export const stateText = (state: string) => STATES[state] ?? 'Unknown';

export function currentText(side: Side): string {
  if (side.current === false) return side.other ?? 'Measured with other settings.';
  return side.current === null ? 'Start the server to see whether these figures still fit it.' : '';
}

/** The side whose settings "Use B" saves: only B of a finished comparison. */
export function usable(result: Result): Side | null {
  const b = result.sides.find((s) => s.side === 'B');
  return (result.state === 'done' || result.state === 'not_restored') && b?.figures ? b : null;
}

/** Every setting "Use B" saves, in words. */
export function settingsText(settings: Side['settings']): string {
  return [...SETTINGS, ...SAMPLING].map((s) => `${s.label}: ${settings[s.key] ?? 'not set'}`).join('; ');
}
