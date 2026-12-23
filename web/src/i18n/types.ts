/**
 * Supported UI locales and direction metadata.
 * Keep this module dependency-free so both browser code and Node tests can import it directly.
 */

export const SUPPORTED_LOCALES = ['en', 'es', 'fr', 'ar'] as const;

export type LocaleCode = (typeof SUPPORTED_LOCALES)[number];

export type TextDirection = 'ltr' | 'rtl';

export const DEFAULT_LOCALE: LocaleCode = 'en';

/** Only the chosen locale tag is persisted in localStorage. */
export const LOCALE_STORAGE_KEY = 'harness.ui.locale.v1';

export interface LocaleMeta {
  readonly code: LocaleCode;
  readonly dir: TextDirection;
  /** Endonym shown in the language picker. */
  readonly nativeName: string;
  /** English name for assistive/diagnostic contexts. */
  readonly englishName: string;
}

export const LOCALE_METADATA: Readonly<Record<LocaleCode, LocaleMeta>> = {
  en: { code: 'en', dir: 'ltr', nativeName: 'English', englishName: 'English' },
  es: { code: 'es', dir: 'ltr', nativeName: 'Español', englishName: 'Spanish' },
  fr: { code: 'fr', dir: 'ltr', nativeName: 'Français', englishName: 'French' },
  ar: { code: 'ar', dir: 'rtl', nativeName: 'العربية', englishName: 'Arabic' },
};

export type MessageParams = Readonly<Record<string, string | number | null | undefined>>;

export type RovingOrientation = 'horizontal' | 'vertical' | 'both';
