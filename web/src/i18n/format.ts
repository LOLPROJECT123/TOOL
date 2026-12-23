/**
 * Safe Intl formatting wrappers.
 * Never throw on invalid inputs, and never silently turn unknown/NaN numbers into 0.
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

function getTemplate(locale: LocaleCode, key: MessageKey): string {
  return FORMAT_CATALOGS[locale]?.[key] ?? en[key];
}

function getUnknownLabel(locale: LocaleCode): string {
  return getTemplate(locale, 'error.unknown');
}

function interpolateCount(template: string, count: string): string {
  return template.replaceAll('{{count}}', count);
}

/**
 * Formats a finite numeric count for the given locale.
 * Returns the localized honest "Unknown" label for NaN, Infinity, null, undefined, or non-numbers.
 */
export function formatCount(
  locale: LocaleCode,
  value: number | null | undefined,
  options?: Intl.NumberFormatOptions,
): string {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    return getUnknownLabel(locale);
  }
  try {
    return new Intl.NumberFormat(locale, options).format(value);
  } catch {
    return String(value);
  }
}

/**
 * Formats a finite currency amount for the given locale and ISO 4217 currency code.
 * Returns the localized honest "Unknown" label for invalid amounts instead of 0 or NaN.
 */
export function formatCurrency(
  locale: LocaleCode,
  amount: number | null | undefined,
  currency = 'USD',
  options?: Intl.NumberFormatOptions,
): string {
  if (typeof amount !== 'number' || !Number.isFinite(amount)) {
    return getUnknownLabel(locale);
  }
  try {
    return new Intl.NumberFormat(locale, {
      style: 'currency',
      currency,
      ...options,
    }).format(amount);
  } catch {
    // Fallback if currency code is invalid/unsupported in this runtime.
    return formatCount(locale, amount, { maximumFractionDigits: 2 });
  }
}

/**
 * Formats a Date, epoch timestamp, or date string using a short locale-appropriate style.
 * Returns the localized honest "Unknown" label for invalid dates.
 */
export function formatShortDate(
  locale: LocaleCode,
  value: Date | number | string | null | undefined,
  options?: Intl.DateTimeFormatOptions,
): string {
  if (value === null || value === undefined || value === '') {
    return getUnknownLabel(locale);
  }
  if (typeof value === 'number' && !Number.isFinite(value)) {
    return getUnknownLabel(locale);
  }
  const date = value instanceof Date ? value : new Date(value);
  if (!Number.isFinite(date.getTime())) {
    return getUnknownLabel(locale);
  }
  try {
    return new Intl.DateTimeFormat(locale, {
      month: 'short',
      day: 'numeric',
      ...options,
    }).format(date);
  } catch {
    return date.toISOString().slice(0, 10);
  }
}

/**
 * Formats a relative offset in minutes (negative = past, positive = future, 0 = just now).
 * Returns the localized honest "Unknown" label for invalid/non-finite inputs.
 */
export function formatRelativeMinutes(
  locale: LocaleCode,
  deltaMinutes: number | null | undefined,
): string {
  if (typeof deltaMinutes !== 'number' || !Number.isFinite(deltaMinutes)) {
    return getUnknownLabel(locale);
  }

  const rounded = Math.round(deltaMinutes);
  if (rounded === 0) {
    return getTemplate(locale, 'time.justNow');
  }

  const absMinutes = Math.abs(rounded);
  const isPast = rounded < 0;

  if (absMinutes < 60) {
    const formatted = formatCount(locale, absMinutes);
    return interpolateCount(
      getTemplate(locale, isPast ? 'time.minutesAgo' : 'time.inMinutes'),
      formatted,
    );
  }

  const absHours = Math.round(absMinutes / 60);
  if (absHours < 24) {
    const formatted = formatCount(locale, absHours);
    return interpolateCount(
      getTemplate(locale, isPast ? 'time.hoursAgo' : 'time.inHours'),
      formatted,
    );
  }

  const absDays = Math.round(absHours / 24);
  const formatted = formatCount(locale, absDays);
  return interpolateCount(
    getTemplate(locale, isPast ? 'time.daysAgo' : 'time.inDays'),
    formatted,
  );
}
