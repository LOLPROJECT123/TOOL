import {
  createContext,
  createElement,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import {
  MIN_TOUCH_TARGET_PX,
  WCAG_AA_LARGE_TEXT_RATIO,
  WCAG_AA_NORMAL_TEXT_RATIO,
  checkHeadingOrder,
  contrastRatio,
  hasAccessibleName,
  meetsTouchTarget,
  meetsWcagAA,
  type AccessibleNameProps,
  type HeadingOrderIssue,
  type HeadingOrderResult,
} from './a11yAudit.ts';
import {
  formatCount,
  formatCurrency,
  formatItemCount,
  formatRelativeMinutes,
  formatShortDate,
} from './format.ts';
import { ar } from './locales/ar.ts';
import { en, type MessageCatalog, type MessageKey } from './locales/en.ts';
import { es } from './locales/es.ts';
import { fr } from './locales/fr.ts';
import {
  DEFAULT_LOCALE,
  LOCALE_METADATA,
  LOCALE_STORAGE_KEY,
  SUPPORTED_LOCALES,
  type LocaleCode,
  type LocaleMeta,
  type MessageParams,
  type RovingOrientation,
  type TextDirection,
} from './types.ts';

export {
  DEFAULT_LOCALE,
  LOCALE_METADATA,
  LOCALE_STORAGE_KEY,
  MIN_TOUCH_TARGET_PX,
  SUPPORTED_LOCALES,
  WCAG_AA_LARGE_TEXT_RATIO,
  WCAG_AA_NORMAL_TEXT_RATIO,
  checkHeadingOrder,
  contrastRatio,
  formatCount,
  formatCurrency,
  formatItemCount,
  formatRelativeMinutes,
  formatShortDate,
  hasAccessibleName,
  meetsTouchTarget,
  meetsWcagAA,
};

export type {
  AccessibleNameProps,
  HeadingOrderIssue,
  HeadingOrderResult,
  LocaleCode,
  LocaleMeta,
  MessageCatalog,
  MessageKey,
  MessageParams,
  RovingOrientation,
  TextDirection,
};

const CATALOGS: Readonly<Record<LocaleCode, MessageCatalog>> = {
  en,
  es,
  fr,
  ar,
};

const SUPPORTED_SET: ReadonlySet<string> = new Set(SUPPORTED_LOCALES);

/**
 * Returns the text direction (`'ltr'` or `'rtl'`) for a locale code.
 */
export function localeDirection(locale: LocaleCode): TextDirection {
  return LOCALE_METADATA[locale]?.dir ?? 'ltr';
}

function matchLocaleTag(tag: string | null | undefined): LocaleCode | null {
  if (typeof tag !== 'string') return null;
  const trimmed = tag.trim().toLowerCase();
  if (!trimmed) return null;

  if (SUPPORTED_SET.has(trimmed)) {
    return trimmed as LocaleCode;
  }

  const primary = trimmed.split(/[-_]/, 1)[0];
  if (primary && SUPPORTED_SET.has(primary)) {
    return primary as LocaleCode;
  }

  return null;
}

/**
 * Resolves the active locale from an optional user preference and browser language list.
 * Matches BCP-47 tags such as `es-MX -> es` and `ar-SA -> ar`, falling back to `en`.
 */
export function resolveLocale(
  preferred?: string | null,
  navigatorLanguages?: readonly string[] | null,
): LocaleCode {
  const fromPreferred = matchLocaleTag(preferred);
  if (fromPreferred) return fromPreferred;

  if (navigatorLanguages) {
    for (const candidate of navigatorLanguages) {
      const matched = matchLocaleTag(candidate);
      if (matched) return matched;
    }
  }

  return DEFAULT_LOCALE;
}

/**
 * Returns the full BCP-47 tag from `navigatorLanguages` when it matches the active `locale`
 * (e.g. `('es', ['es-MX']) -> 'es-MX'`), otherwise falls back to `locale`.
 */
export function resolveNumberLocaleTag(
  locale: LocaleCode,
  navigatorLanguages?: readonly string[] | null,
): string {
  const candidates =
    navigatorLanguages !== undefined
      ? navigatorLanguages
      : typeof navigator !== 'undefined' && Array.isArray(navigator.languages)
        ? navigator.languages
        : typeof navigator !== 'undefined' && navigator.language
          ? [navigator.language]
          : null;

  if (candidates) {
    for (const candidate of candidates) {
      if (typeof candidate !== 'string') continue;
      const trimmed = candidate.trim();
      if (!trimmed) continue;
      if (matchLocaleTag(trimmed) === locale) {
        return trimmed.replace(/_/g, '-');
      }
    }
  }

  return locale;
}

/**
 * Plain-text message lookup with automatic fallback to English and safe `{{param}}` interpolation.
 * Does not parse or inject HTML.
 */
export function translate(
  locale: LocaleCode,
  key: MessageKey,
  params?: MessageParams,
): string {
  const activeCatalog = Object.prototype.hasOwnProperty.call(CATALOGS, locale)
    ? CATALOGS[locale]
    : en;
  const localized = Object.prototype.hasOwnProperty.call(activeCatalog, key)
    ? activeCatalog[key]
    : '';
  const fallback = Object.prototype.hasOwnProperty.call(en, key) ? en[key] : '';
  const template = localized || fallback || String(key);

  if (!params) return template;

  return template.replace(/\{\{\s*([a-zA-Z0-9_]+)\s*\}\}/g, (match, name: string) => {
    if (!Object.prototype.hasOwnProperty.call(params, name)) {
      return match;
    }
    const value = params[name];
    if (value === null || value === undefined) {
      return match;
    }
    return String(value);
  });
}

/**
 * Pure roving tabindex navigation math (RTL-aware for horizontal arrows).
 * Returns the next index, or `null` if the key does not move focus.
 */
export function getNextRovingIndex(
  key: string,
  currentIndex: number,
  count: number,
  orientation: RovingOrientation = 'horizontal',
  dir: TextDirection = 'ltr',
): number | null {
  if (!Number.isInteger(count) || count <= 0) return null;

  const normalized = ((currentIndex % count) + count) % count;

  if (key === 'Home') return 0;
  if (key === 'End') return count - 1;

  const allowHorizontal = orientation === 'horizontal' || orientation === 'both';
  const allowVertical = orientation === 'vertical' || orientation === 'both';

  let delta = 0;
  if (allowHorizontal && key === 'ArrowRight') {
    delta = dir === 'rtl' ? -1 : 1;
  } else if (allowHorizontal && key === 'ArrowLeft') {
    delta = dir === 'rtl' ? 1 : -1;
  } else if (allowVertical && key === 'ArrowDown') {
    delta = 1;
  } else if (allowVertical && key === 'ArrowUp') {
    delta = -1;
  } else {
    return null;
  }

  return (normalized + delta + count) % count;
}

/**
 * Reads only the persisted locale tag from localStorage with safe error handling.
 */
export function readStoredLocale(): string | null {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return null;
    return window.localStorage.getItem(LOCALE_STORAGE_KEY);
  } catch {
    return null;
  }
}

/**
 * Persists only the chosen locale tag to localStorage with safe error handling.
 */
export function writeStoredLocale(locale: LocaleCode): void {
  try {
    if (typeof window === 'undefined' || !window.localStorage) return;
    window.localStorage.setItem(LOCALE_STORAGE_KEY, locale);
  } catch {
    // Ignore storage quota or private-mode access errors.
  }
}

export interface I18nContextValue {
  readonly locale: LocaleCode;
  readonly numberLocale: string;
  readonly dir: TextDirection;
  readonly setLocale: (next: LocaleCode) => void;
  readonly t: (key: MessageKey, params?: MessageParams) => string;
  readonly formatCount: (value: number | null | undefined, options?: Intl.NumberFormatOptions) => string;
  readonly formatCurrency: (
    amount: number | null | undefined,
    currency?: string,
    options?: Intl.NumberFormatOptions,
  ) => string;
  readonly formatShortDate: (
    value: Date | number | string | null | undefined,
    options?: Intl.DateTimeFormatOptions,
  ) => string;
  readonly formatRelativeMinutes: (deltaMinutes: number | null | undefined) => string;
  readonly supportedLocales: readonly LocaleCode[];
  readonly localeMetadata: Readonly<Record<LocaleCode, LocaleMeta>>;
}

function createFallbackContext(locale: LocaleCode): I18nContextValue {
  const numberLocale = locale;
  return {
    locale,
    numberLocale,
    dir: localeDirection(locale),
    setLocale: () => {},
    t: (key, params) => translate(locale, key, params),
    formatCount: (value, options) => formatCount(numberLocale, value, options),
    formatCurrency: (amount, currency, options) =>
      formatCurrency(numberLocale, amount, currency, options),
    formatShortDate: (value, options) => formatShortDate(numberLocale, value, options),
    formatRelativeMinutes: (deltaMinutes) => formatRelativeMinutes(numberLocale, deltaMinutes),
    supportedLocales: SUPPORTED_LOCALES,
    localeMetadata: LOCALE_METADATA,
  };
}

const I18nContext = createContext<I18nContextValue>(createFallbackContext(DEFAULT_LOCALE));

export interface LocaleProviderProps {
  readonly initialLocale?: LocaleCode;
  readonly children?: ReactNode;
}

/**
 * Returns the saved locale choice if valid, or defaults to `'en'`.
 * Does NOT auto-switch to browser languages while screens are still in English.
 */
export function getStoredOrDefaultLocale(stored?: string | null): LocaleCode {
  const candidate = stored !== undefined ? stored : readStoredLocale();
  return matchLocaleTag(candidate) ?? DEFAULT_LOCALE;
}

function detectInitialLocale(initialLocale?: LocaleCode): LocaleCode {
  if (initialLocale && SUPPORTED_SET.has(initialLocale)) {
    return initialLocale;
  }
  return getStoredOrDefaultLocale();
}

/**
 * Provides the active locale, direction (`ltr`/`rtl`), translation helper, and safe Intl formatters.
 * Synchronizes `document.documentElement.lang` and `document.documentElement.dir`.
 */
export function LocaleProvider({ initialLocale, children }: LocaleProviderProps) {
  const [locale, setLocaleState] = useState<LocaleCode>(() => detectInitialLocale(initialLocale));
  const numberLocale = useMemo(() => resolveNumberLocaleTag(locale), [locale]);
  const dir = localeDirection(locale);

  useEffect(() => {
    if (typeof document === 'undefined') return;
    document.documentElement.lang = locale;
    document.documentElement.dir = dir;
  }, [locale, dir]);

  const setLocale = useCallback((next: LocaleCode) => {
    const resolved = resolveLocale(next);
    setLocaleState(resolved);
    writeStoredLocale(resolved);
  }, []);

  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      numberLocale,
      dir,
      setLocale,
      t: (key, params) => translate(locale, key, params),
      formatCount: (val, options) => formatCount(numberLocale, val, options),
      formatCurrency: (amount, currency, options) =>
        formatCurrency(numberLocale, amount, currency, options),
      formatShortDate: (val, options) => formatShortDate(numberLocale, val, options),
      formatRelativeMinutes: (delta) => formatRelativeMinutes(numberLocale, delta),
      supportedLocales: SUPPORTED_LOCALES,
      localeMetadata: LOCALE_METADATA,
    }),
    [locale, numberLocale, dir, setLocale],
  );

  return createElement(I18nContext.Provider, { value }, children);
}

/**
 * Hook returning the active locale, direction, `t()`, and safe formatters.
 */
export function useI18n(): I18nContextValue {
  return useContext(I18nContext);
}
