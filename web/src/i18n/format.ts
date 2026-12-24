/**
 * Safe Intl formatting wrappers.
 * Never throw on invalid inputs, and never silently turn unknown/NaN numbers into 0.
 * Preserves full BCP-47 tags (e.g. `es-MX`) when calling `Intl.*` formatters.
 */

import { ar } from './locales/ar.ts';
import { en, type MessageKey } from './locales/en.ts';
import { es } from './locales/es.ts';
import { fr } from './locales/fr.ts';
import type { LocaleCode } from './types.ts';

const FORMAT_CATALOGS: Readonly<Record<LocaleCode, Readonly<Record<MessageKey, string>>>> = {
  en,
  es,
  fr,
  ar,
};

function toBaseLocale(localeTag: string): LocaleCode {
  const primary = localeTag.trim().toLowerCase().split(/[-_]/, 1)[0];
  if (primary === 'es' || primary === 'fr' || primary === 'ar') return primary;
  return 'en';
}

function getTemplate(localeTag: string, key: MessageKey): string {
  const base = toBaseLocale(localeTag);
  return FORMAT_CATALOGS[base]?.[key] ?? en[key];
}

function getUnknownLabel(localeTag: string): string {
  return getTemplate(localeTag, 'error.unknown');
}

function interpolateCount(template: string, count: string): string {
  return template.replaceAll('{{count}}', count);
}

const LESS_THAN_TEMPLATE: Readonly<Record<LocaleCode, string>> = {
  en: 'less than {{amount}}',
  es: 'menos de {{amount}}',
  fr: 'moins de {{amount}}',
  ar: 'أقل من {{amount}}',
};

function formatLessThanSmallCost(
  localeTag: string,
  normalizedCurrency: string,
  fallbackCurrency: string,
): string {
  const base = toBaseLocale(localeTag);
  const template = LESS_THAN_TEMPLATE[base] ?? LESS_THAN_TEMPLATE.en;
  const code = normalizedCurrency || fallbackCurrency;
  let threshold: string;
  try {
    threshold = new Intl.NumberFormat(localeTag, {
      style: 'currency',
      currency: code,
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    }).format(0.01);
  } catch {
    threshold = `${formatCount(localeTag, 0.01, {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    })} ${code}`.trim();
  }
  return template.replaceAll('{{amount}}', threshold);
}

const ITEM_COUNT_FORMS: Readonly<
  Record<LocaleCode, Partial<Record<Intl.LDMLPluralRule, string>> & { other: string }>
> = {
  en: {
    one: '{{count}} item',
    other: '{{count}} items',
  },
  es: {
    one: '{{count}} elemento',
    other: '{{count}} elementos',
  },
  fr: {
    one: '{{count}} élément',
    other: '{{count}} éléments',
  },
  ar: {
    zero: 'لا عناصر',
    one: 'عنصر واحد',
    two: 'عنصران',
    few: '{{count}} عناصر',
    many: '{{count}} عنصرًا',
    other: '{{count}} عنصر',
  },
};

/**
 * Formats a finite numeric count for the given BCP-47 locale tag (e.g. `es-MX`).
 * Returns the localized honest "Unknown" label for NaN, Infinity, null, undefined, or non-numbers.
 */
export function formatCount(
  localeTag: string,
  value: number | null | undefined,
  options?: Intl.NumberFormatOptions,
): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    return getUnknownLabel(localeTag);
  }
  try {
    return new Intl.NumberFormat(localeTag, options).format(value);
  } catch {
    return String(value);
  }
}

/**
 * Formats an item count with `Intl.PluralRules` across `en`, `es`, `fr`, and `ar`
 * (including Arabic zero/one/two/few/many/other forms).
 */
export function formatItemCount(
  localeTag: string,
  count: number | null | undefined,
): string {
  if (typeof count !== 'number' || !Number.isFinite(count)) {
    return getUnknownLabel(localeTag);
  }
  const base = toBaseLocale(localeTag);
  const forms = ITEM_COUNT_FORMS[base] ?? ITEM_COUNT_FORMS.en;
  let rule: Intl.LDMLPluralRule = 'other';
  try {
    rule = new Intl.PluralRules(localeTag).select(count);
  } catch {
    rule = count === 1 ? 'one' : 'other';
  }
  const template = forms[rule] ?? forms.other;
  return interpolateCount(template, formatCount(localeTag, count));
}

/**
 * Formats a finite currency amount for the given BCP-47 locale tag and ISO 4217 currency code.
 * - Returns the localized honest "Unknown" label for invalid amounts instead of 0 or NaN.
 * - Small positive amounts (`0 < amount < 0.01`) are never rounded down to `$0.00`.
 * - Unknown/unrecognized currency codes are appended visibly rather than silently dropped.
 */
export function formatCurrency(
  localeTag: string,
  amount: number | null | undefined,
  currency = 'USD',
  options?: Intl.NumberFormatOptions,
): string {
  if (typeof amount !== 'number' || !Number.isFinite(amount)) {
    return getUnknownLabel(localeTag);
  }
  const normalizedCurrency = currency.trim().toUpperCase();
  const hasHighPrecision =
    typeof options?.maximumFractionDigits === 'number' && options.maximumFractionDigits > 2;
  if (amount > 0 && amount < 0.01 && !hasHighPrecision) {
    return formatLessThanSmallCost(localeTag, normalizedCurrency, currency);
  }
  try {
    return new Intl.NumberFormat(localeTag, {
      style: 'currency',
      currency: normalizedCurrency || currency,
      ...options,
    }).format(amount);
  } catch {
    // Fallback if currency code is invalid/unsupported: keep the raw currency code visible.
    const formatted = formatCount(localeTag, amount, {
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    });
    return normalizedCurrency ? `${formatted} ${normalizedCurrency}` : formatted;
  }
}

const DATE_ONLY_PATTERN = /^(\d{4})-(\d{2})-(\d{2})$/;

function parseDateValue(value: Date | number | string): Date {
  if (value instanceof Date) return value;
  if (typeof value === 'string') {
    const match = DATE_ONLY_PATTERN.exec(value.trim());
    if (match) {
      const year = Number(match[1]);
      const month = Number(match[2]);
      const day = Number(match[3]);
      // Parse YYYY-MM-DD in local calendar time with round-trip validation so invalid dates
      // (e.g. '2026-02-31', '2026-13-45') and years < 100 (e.g. '0050-05-01') never overflow or shift.
      const d = new Date(0);
      d.setFullYear(year, month - 1, day);
      if (d.getFullYear() !== year || d.getMonth() !== month - 1 || d.getDate() !== day) {
        return new Date(NaN);
      }
      return d;
    }
  }
  return new Date(value);
}

/**
 * Formats a Date, epoch timestamp, or date string using a short locale-appropriate style.
 * - Date-only `YYYY-MM-DD` strings are parsed as local calendar dates.
 * - Includes the year when it differs from the current calendar year (unless overridden in `options`).
 * - Returns the localized honest "Unknown" label for invalid dates.
 */
export function formatShortDate(
  localeTag: string,
  value: Date | number | string | null | undefined,
  options?: Intl.DateTimeFormatOptions,
): string {
  if (value === null || value === undefined || value === '') {
    return getUnknownLabel(localeTag);
  }
  if (typeof value === 'number' && !Number.isFinite(value)) {
    return getUnknownLabel(localeTag);
  }
  const date = parseDateValue(value);
  if (!Number.isFinite(date.getTime())) {
    return getUnknownLabel(localeTag);
  }
  const currentYear = new Date().getFullYear();
  const includeYear =
    options?.year !== undefined ? options.year : date.getFullYear() !== currentYear ? 'numeric' : undefined;

  const formatOptions: Intl.DateTimeFormatOptions = {
    month: 'short',
    day: 'numeric',
    ...(includeYear ? { year: includeYear } : {}),
    ...options,
  };
  try {
    return new Intl.DateTimeFormat(localeTag, formatOptions).format(date);
  } catch {
    return date.toISOString().slice(0, 10);
  }
}

/**
 * Formats a relative offset in minutes (negative = past, positive = future, 0 = just now).
 * Returns the localized honest "Unknown" label for invalid/non-finite inputs.
 */
export function formatRelativeMinutes(
  localeTag: string,
  deltaMinutes: number | null | undefined,
): string {
  if (typeof deltaMinutes !== 'number' || !Number.isFinite(deltaMinutes)) {
    return getUnknownLabel(localeTag);
  }

  const rounded = Math.round(deltaMinutes);
  if (rounded === 0) {
    return getTemplate(localeTag, 'time.justNow');
  }

  const absMinutes = Math.abs(rounded);
  const isPast = rounded < 0;

  if (absMinutes < 60) {
    const formatted = formatCount(localeTag, absMinutes);
    return interpolateCount(
      getTemplate(localeTag, isPast ? 'time.minutesAgo' : 'time.inMinutes'),
      formatted,
    );
  }

  const absHours = Math.round(absMinutes / 60);
  if (absHours < 24) {
    const formatted = formatCount(localeTag, absHours);
    return interpolateCount(
      getTemplate(localeTag, isPast ? 'time.hoursAgo' : 'time.inHours'),
      formatted,
    );
  }

  const absDays = Math.round(absHours / 24);
  const formatted = formatCount(localeTag, absDays);
  return interpolateCount(
    getTemplate(localeTag, isPast ? 'time.daysAgo' : 'time.inDays'),
    formatted,
  );
}
